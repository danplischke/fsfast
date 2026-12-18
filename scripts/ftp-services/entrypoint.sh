#!/bin/sh
# Creates the test user and a CA with a server certificate (kept in /state, so
# tests trust /state/ca.crt), then runs the image's server.
set -eu
mkdir -p /state /srv/ftp-anon/pub /var/run/vsftpd/empty
if ! id fsfast >/dev/null 2>&1; then
  useradd -m -d /home/fsfast -s /bin/sh fsfast
  echo 'fsfast:fsfastpw' | chpasswd
fi
echo 'anonymous read-only area' > /srv/ftp-anon/pub/README
chmod 555 /srv/ftp-anon
if [ ! -s /state/ca.crt ] || [ ! -s /state/server.crt ] || [ ! -s /state/server.key ]; then
  # A CA and a server certificate signed by it: clients trust /state/ca.crt.
  # (A self-signed certificate used as its own trust anchor is refused by
  # verifiers that do not accept a CA certificate as an end entity.)
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
    -keyout /state/ca.key -out /state/ca.crt -subj '/CN=fsfast test CA' \
    >/dev/null 2>&1
  openssl req -newkey rsa:2048 -nodes -keyout /state/server.key \
    -out /state/server.csr -subj '/CN=localhost' >/dev/null 2>&1
  printf '%s\n' 'subjectAltName=DNS:localhost,IP:127.0.0.1' \
    'basicConstraints=CA:FALSE' 'keyUsage=digitalSignature,keyEncipherment' \
    'extendedKeyUsage=serverAuth' > /state/server.ext
  openssl x509 -req -in /state/server.csr -CA /state/ca.crt \
    -CAkey /state/ca.key -CAcreateserial -days 3650 \
    -extfile /state/server.ext -out /state/server.crt >/dev/null 2>&1
  chmod 600 /state/server.key /state/ca.key
fi
if [ "$SERVER" = vsftpd ]; then
  exec vsftpd /etc/fsfast/vsftpd.conf
fi
exec proftpd --nodaemon --config /etc/fsfast/proftpd.conf
