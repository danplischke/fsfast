# FTP test servers for fsfast-ftp (docs/phases/ftp-plan.md, section 9):
# vsftpd (LIST only, TLS session reuse required) or ProFTPD (MLSD, mod_tls,
# session reuse required by default), started by run.sh. Debian's two
# packages conflict, so there is one image per server:
#   docker build --build-arg SERVER=vsftpd  -t fsfast-ftp-vsftpd  .
#   docker build --build-arg SERVER=proftpd -t fsfast-ftp-proftpd .
# Another Debian-like base (ubuntu:24.04) where Debian's package host cannot
# be reached: FSFAST_FTP_BASE_IMAGE of run.sh.
ARG BASE=debian:stable-slim
FROM ${BASE}
ARG SERVER
ENV SERVER=${SERVER}
RUN apt-get update \
 && if [ "$SERVER" = vsftpd ]; then pkgs=vsftpd; else pkgs="proftpd-core proftpd-mod-crypto"; fi \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      $pkgs openssl \
 && rm -rf /var/lib/apt/lists/*
COPY vsftpd.conf /etc/fsfast/vsftpd.conf
COPY proftpd.conf /etc/fsfast/proftpd.conf
COPY entrypoint.sh /entrypoint.sh
ENTRYPOINT ["/entrypoint.sh"]
