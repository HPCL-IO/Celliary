FROM docker.io/library/debian:trixie
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      systemd systemd-sysv dbus openssh-server sudo ca-certificates curl \
      podman fuse-overlayfs uidmap slirp4netns netavark aardvark-dns \
      nftables chrony wireguard-tools iproute2 iputils-ping procps less \
      python3 ansible-core \
 && rm -rf /var/lib/apt/lists/* \
 && systemctl enable ssh \
 && systemctl mask systemd-logind.service getty.target console-getty.service chrony.service systemd-modules-load.service \
 && sed -i 's/^#\?PermitRootLogin.*/PermitRootLogin yes/' /etc/ssh/sshd_config \
 && mkdir -p /etc/containers /etc/systemd/system/service.d
COPY storage.conf containers.conf /etc/containers/
COPY keyring.conf /etc/systemd/system/service.d/10-celliary-harness-keyring.conf
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
