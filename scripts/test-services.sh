#!/usr/bin/env bash
# Start local test services for fsfast integration tests and benchmarks.
#   scripts/test-services.sh start|stop|env|status|diagnose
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
#   Web    (optional, not started by a bare `start`) foreign HTTP servers and
#          forward proxies for the HTTP client (docs/phases/http-client-plan.md,
#          group L), all with one test CA made on the first start:
#          nginx   http :18080, https :18443 (8 streams and 100 requests per
#                  connection, WebDAV PUT and DELETE under /dav/)
#          caddy   http :18081, https :18444
#          nghttpd https :18445
#          squid   http proxy :13128, Basic auth fsfast / fsfastpw
#          envoy   https proxy speaking HTTP/2 :13129
#          The images are pinned by digest. nghttpd and squid have no image
#          from Docker's official set or their own project, so none is named
#          here: FSFAST_NGHTTPD_IMAGE and FSFAST_SQUID_IMAGE take one
#          (`name@sha256:...`), and without it `start web` starts the others
#          and then fails.
#            start web             start all          env web   the settings
#            start web nginx envoy start only these
#            stop web              stop these five and nothing else (a bare
#                                  `stop` leaves them alone)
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

# The group `web`: name:port to probe. Tag and digest of each image; the
# digest is of the multi-architecture index, and it is what counts.
WEB_SERVICES="nginx:18443 caddy:18444 nghttpd:18445 squid:13128 envoy:13129"
NGINX_IMAGE="nginx:1.30.9-alpine@sha256:83cc137be6094da4a311e2882a048eb15d463ff06250f4c05dd611d27468bdce"
CADDY_IMAGE="caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0"
ENVOY_IMAGE="envoyproxy/envoy:distroless-v1.39.6@sha256:1cac8b3a2f72d5a0918f54d7b49e68aae0b0ba325c2d50c8a9a3fff7a4d1f994"
# No official image: see the head of this file.
NGHTTPD_IMAGE="${FSFAST_NGHTTPD_IMAGE:-}"
SQUID_IMAGE="${FSFAST_SQUID_IMAGE:-}"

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

# The files the web containers read: the test CA, a certificate for
# localhost, 127.0.0.1, ::1 and the containers' names, content, and the
# configurations. Written on every start, except for the CA and the
# certificate, which running tests may hold.
web_files() {
  local d="$STATE/web"
  mkdir -p "$d/tls" "$d/www" "$d/conf"
  if [ ! -f "$d/tls/server.pem" ]; then
    cat >"$d/tls/openssl.cnf" <<'CONF'
[req]
distinguished_name = dn
prompt = no
[dn]
CN = fsfast web test
[ca]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
[server]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = serverAuth
authorityKeyIdentifier = keyid
subjectAltName = DNS:localhost, DNS:*.web.test, IP:127.0.0.1, IP:0:0:0:0:0:0:0:1
CONF
    # Valid for less than 825 days: Apple's verifier refuses more.
    openssl ecparam -name prime256v1 -genkey -noout -out "$d/tls/ca.key" &&
      openssl req -x509 -new -key "$d/tls/ca.key" -subj "/CN=fsfast web test CA" -days 800 \
        -config "$d/tls/openssl.cnf" -extensions ca -out "$d/tls/ca.pem" &&
      openssl ecparam -name prime256v1 -genkey -noout -out "$d/tls/server.key" &&
      openssl req -new -key "$d/tls/server.key" -config "$d/tls/openssl.cnf" -out "$d/tls/server.csr" &&
      openssl x509 -req -in "$d/tls/server.csr" -CA "$d/tls/ca.pem" -CAkey "$d/tls/ca.key" \
        -set_serial 2 -days 800 -extfile "$d/tls/openssl.cnf" -extensions server \
        -out "$d/tls/server.tmp" 2>/dev/null || return 1
    # The servers do not run as this user. A key for a test on loopback.
    chmod 644 "$d/tls/server.key"
    mv "$d/tls/server.tmp" "$d/tls/server.pem"
  fi
  printf 'hello\n' >"$d/www/hello.txt"
  [ -f "$d/www/8mib.bin" ] || head -c 8388608 /dev/urandom >"$d/www/8mib.bin"

  cat >"$d/conf/nginx.conf" <<'CONF'
user nginx;
events { worker_connections 1024; }
http {
  include /etc/nginx/mime.types;
  access_log off;
  server {
    listen 18080;
    listen 18443 ssl;
    http2 on;
    ssl_certificate /web/tls/server.pem;
    ssl_certificate_key /web/tls/server.key;
    # Both limits are met in the middle of a run on purpose.
    http2_max_concurrent_streams 8;
    keepalive_requests 100;
    client_max_body_size 0;
    root /web/www;
    location /dav/ {
      root /tmp;
      dav_methods PUT DELETE;
      create_full_put_path on;
    }
    location = /redirect { return 302 /hello.txt; }
  }
}
CONF
  cat >"$d/conf/Caddyfile" <<'CONF'
{
  admin off
  auto_https off
}
(site) {
  root * /web/www
  redir /redirect /hello.txt 302
  file_server
}
http://:18081 {
  import site
}
https://:18444 {
  tls /web/tls/server.pem /web/tls/server.key
  import site
}
CONF
  # The hash is `openssl passwd -apr1 -salt fsfast fsfastpw`.
  echo "fsfast:$(openssl passwd -apr1 -salt fsfast fsfastpw)" >"$d/conf/squid.users"
  cat >"$d/conf/squid.conf" <<'CONF'
http_port 13128
auth_param basic program /usr/lib/squid/basic_ncsa_auth /web/conf/squid.users
auth_param basic realm fsfast
acl known proxy_auth REQUIRED
http_access allow known
http_access deny all
cache deny all
shutdown_lifetime 1 seconds
CONF
  cat >"$d/conf/envoy.yaml" <<'CONF'
static_resources:
  listeners:
  - name: proxy
    address: { socket_address: { address: 0.0.0.0, port_value: 13129 } }
    filter_chains:
    - transport_socket:
        name: envoy.transport_sockets.tls
        typed_config:
          "@type": type.googleapis.com/envoy.extensions.transport_sockets.tls.v3.DownstreamTlsContext
          common_tls_context:
            alpn_protocols: [h2, http/1.1]
            tls_certificates:
            - certificate_chain: { filename: /web/tls/server.pem }
              private_key: { filename: /web/tls/server.key }
      filters:
      - name: envoy.filters.network.http_connection_manager
        typed_config:
          "@type": type.googleapis.com/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager
          stat_prefix: proxy
          http2_protocol_options: { allow_connect: true }
          upgrade_configs: [ { upgrade_type: CONNECT } ]
          route_config:
            virtual_hosts:
            - name: any
              domains: ["*"]
              routes:
              - match: { connect_matcher: {} }
                route:
                  cluster: any
                  upgrade_configs: [ { upgrade_type: CONNECT, connect_config: {} } ]
              - match: { prefix: "/" }
                route: { cluster: any }
          http_filters:
          - name: envoy.filters.http.dynamic_forward_proxy
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.filters.http.dynamic_forward_proxy.v3.FilterConfig
              dns_cache_config: &dns { name: dns, dns_lookup_family: V4_ONLY }
          - name: envoy.filters.http.router
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.filters.http.router.v3.Router
  clusters:
  - name: any
    lb_policy: CLUSTER_PROVIDED
    cluster_type:
      name: envoy.clusters.dynamic_forward_proxy
      typed_config:
        "@type": type.googleapis.com/envoy.extensions.clusters.dynamic_forward_proxy.v3.ClusterConfig
        dns_cache_config: *dns
CONF
}

# web_run <name> <docker options and image> [-- arguments of the container]
# The containers share a network, so that the proxies reach the servers as
# `<name>.web.test` on the ports the host has too.
web_run() {
  local name="$1"
  shift
  docker rm -f "fsfast-web-$name" >/dev/null 2>&1 || true
  docker run -d --name "fsfast-web-$name" --network fsfast-web \
    --network-alias "$name.web.test" -v "$STATE/web:/web:ro" "$@" >/dev/null
}

start_web_nginx() {
  web_run nginx -p 127.0.0.1:18080:18080 -p 127.0.0.1:18443:18443 "$NGINX_IMAGE" \
    sh -c 'mkdir -p /tmp/dav && chown nginx /tmp/dav && exec nginx -c /web/conf/nginx.conf -g "daemon off;"'
}

start_web_caddy() {
  web_run caddy -p 127.0.0.1:18081:18081 -p 127.0.0.1:18444:18444 "$CADDY_IMAGE" \
    caddy run --config /web/conf/Caddyfile --adapter caddyfile
}

start_web_envoy() {
  web_run envoy -p 127.0.0.1:13129:13129 "$ENVOY_IMAGE" -c /web/conf/envoy.yaml --log-level warning
}

start_web_nghttpd() {
  pinned nghttpd FSFAST_NGHTTPD_IMAGE "$NGHTTPD_IMAGE" || return 1
  web_run nghttpd -p 127.0.0.1:18445:18445 --entrypoint nghttpd "$NGHTTPD_IMAGE" \
    -d /web/www 18445 /web/tls/server.key /web/tls/server.pem
}

start_web_squid() {
  pinned squid FSFAST_SQUID_IMAGE "$SQUID_IMAGE" || return 1
  web_run squid -p 127.0.0.1:13128:13128 --entrypoint squid "$SQUID_IMAGE" \
    -N -f /web/conf/squid.conf
}

# pinned <service> <variable> <image>: only an image named by its digest.
pinned() {
  case "$3" in
    *@sha256:*) ;;
    "")
      echo "ERROR: $1 has no pinned image (neither Docker's official set nor the project publishes one); set $2=name@sha256:... to use one" >&2
      return 1
      ;;
    *)
      echo "ERROR: $2=$3 is not pinned by digest (name@sha256:...)" >&2
      return 1
      ;;
  esac
}

# start_web [service...]: all five without arguments. Leaves alone what is
# up, starts what it can, and fails if anything asked for is not up.
start_web() {
  local svc name port wanted="$*" failed=""
  for name in $wanted; do
    case " $WEB_SERVICES" in
      *" $name:"*) ;;
      *) echo "ERROR: no web service '$name' (there are: $WEB_SERVICES)" >&2; return 2 ;;
    esac
  done
  ensure_docker
  docker info >/dev/null 2>&1 || { echo "ERROR: docker does not answer" >&2; return 1; }
  web_files || { echo "ERROR: cannot make the test certificates (openssl)" >&2; return 1; }
  docker network inspect fsfast-web >/dev/null 2>&1 || docker network create fsfast-web >/dev/null || return 1
  for svc in $WEB_SERVICES; do
    name="${svc%%:*}" port="${svc#*:}"
    if [ -n "$wanted" ]; then case " $wanted " in *" $name "*) ;; *) continue ;; esac; fi
    if web_up "$name" "$port"; then echo "web-$name already up" >&2; continue; fi
    if "start_web_$name"; then
      for _ in $(seq 30); do web_up "$name" "$port" && break; sleep 1; done
      web_up "$name" "$port" && continue
      echo "ERROR: web-$name does not listen; its log:" >&2
      docker logs --tail 20 "fsfast-web-$name" >&2 || true
    fi
    failed="$failed $name"
  done
  [ -z "$failed" ] || { echo "ERROR: not up:$failed" >&2; return 1; }
}

# Whether a web service listens. Docker's port forwarding accepts before the
# server in the container does, so ask the container too.
web_up() {
  is_up "$2" && [ "$(docker inspect -f '{{.State.Running}}' "fsfast-web-$1" 2>/dev/null)" = true ] &&
    curl -sk --noproxy '*' --max-time 5 -o /dev/null "$(web_url "$1" "$2")"
}

web_url() {
  if [ "$1" = squid ]; then echo "http://127.0.0.1:$2/"; else echo "https://127.0.0.1:$2/"; fi
}

case "$cmd" in
  start)
    mkdir -p "$STATE"
    if [ "${2:-}" = "web" ]; then
      shift 2
      start_web "$@" || exit $?
      "$0" env web
      exit 0
    fi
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
    if [ "${2:-}" = "web" ]; then
      for svc in $WEB_SERVICES; do
        docker rm -f "fsfast-web-${svc%%:*}" >/dev/null 2>&1 || true
      done
      docker network rm fsfast-web >/dev/null 2>&1 || true
      exit 0
    fi
    docker rm -f fsfast-s3 fsfast-gcs fsfast-azure fsfast-toxiproxy >/dev/null 2>&1 || true
    pkill -f "smbd.*$STATE/smb/smb.conf" || true
    [ -f "$STATE/sftp/sshd.pid" ] && kill "$(cat "$STATE/sftp/sshd.pid")" || true
    ;;
  env)
    if [ "${2:-}" = "web" ]; then
      # Only on request, as for the proxy.
      cat <<ENV
export NO_PROXY="127.0.0.1,localhost" no_proxy="127.0.0.1,localhost"
export FSFAST_TEST_WEB_CA=$STATE/web/tls/ca.pem
ENV
      # Only what is up: a test skips what has no variable.
      while read -r name port vars; do
        if web_up "$name" "$port"; then echo "export $vars"; fi
      done <<ENV
nginx 18443 FSFAST_TEST_WEB_NGINX_HTTP=http://127.0.0.1:18080 FSFAST_TEST_WEB_NGINX_HTTPS=https://127.0.0.1:18443 FSFAST_TEST_WEB_NGINX_PROXIED=https://nginx.web.test:18443
caddy 18444 FSFAST_TEST_WEB_CADDY_HTTP=http://127.0.0.1:18081 FSFAST_TEST_WEB_CADDY_HTTPS=https://127.0.0.1:18444 FSFAST_TEST_WEB_CADDY_PROXIED=https://caddy.web.test:18444
nghttpd 18445 FSFAST_TEST_WEB_NGHTTPD_HTTPS=https://127.0.0.1:18445 FSFAST_TEST_WEB_NGHTTPD_PROXIED=https://nghttpd.web.test:18445
squid 13128 FSFAST_TEST_WEB_SQUID=http://127.0.0.1:13128 FSFAST_TEST_WEB_SQUID_USER=fsfast FSFAST_TEST_WEB_SQUID_PASSWORD=fsfastpw
envoy 13129 FSFAST_TEST_WEB_ENVOY=https://127.0.0.1:13129
ENV
      exit 0
    fi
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
    for svc in $WEB_SERVICES; do
      name="web-${svc%%:*}"
      if web_up "${svc%%:*}" "${svc#*:}"; then echo "$name up"; else echo "$name off (optional: start web)"; fi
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
    echo "usage: $0 start [proxy|web [service...]]|stop [web]|env [proxy|web]|status|diagnose" >&2
    exit 2
    ;;
esac
