#!/bin/bash
# Guest setup for the EC2 round image: what the Proxmox round template has beyond its
# base OS, then the template recipe itself. $1 tree dir, $2 toolchain, $3 CARGO_HOME,
# $4 optional space-separated checkouts of registered repos: their deploy/runner-deps.sh
# declares the nextest pin and must pass --check on the finished image.
# Hashed into the recipe (round-vm recipe-sha): editing it makes every older image stale.
set -euo pipefail
tree="$1" toolchain="$2" cache_home="${3:-${HOME:-/root}/.cargo}" foreign="${4:-}"
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq podman git curl build-essential pkg-config libssl-dev openssh-server jq sqlite3 xz-utils python3 make bubblewrap busybox-static docker.io rootlesskit uidmap slirp4netns dbus-user-session systemd-container
systemctl enable --now ssh
mkdir -p /root/.ssh && chmod 700 /root/.ssh
# The daemon a test needing `docker-rootless` reaches: rootless, under its own user. The package's
# rootful daemon is never offered.
systemctl disable --now docker.service docker.socket containerd.service
systemctl mask docker.service docker.socket
docker_user=spira-docker docker_home=/var/lib/spira-docker
docker_sock="$docker_home/sock/spira-test-docker.sock"
id "$docker_user" >/dev/null 2>&1 || useradd --system --create-home --home-dir "$docker_home" --shell /usr/sbin/nologin "$docker_user"
grep -q "^$docker_user:" /etc/subuid || usermod --add-subuids 1000000-1065535 --add-subgids 1000000-1065535 "$docker_user"
# The pass reaches the socket by group, also from inside the test sandbox's user namespace.
usermod -aG "$docker_user" root
install -d -m 0750 -o "$docker_user" -g "$docker_user" "$docker_home" "$docker_home/sock"
mkdir -p /etc/systemd/system/user@.service.d /var/lib/systemd/linger
printf '[Service]\nDelegate=cpu cpuset io memory pids\n' > /etc/systemd/system/user@.service.d/spira-delegate.conf
cat > /etc/systemd/user/spira-rootless-docker.service <<UNIT
[Unit]
Description=rootless Docker daemon for round tests
ConditionUser=$docker_user
[Service]
Environment=PATH=/usr/bin:/usr/sbin:/bin:/sbin
ExecStart=/usr/share/docker.io/contrib/dockerd-rootless.sh --host unix://$docker_sock --group root
Type=notify
NotifyAccess=all
Delegate=yes
Restart=on-failure
[Install]
WantedBy=default.target
UNIT
systemctl --global enable spira-rootless-docker.service
touch "/var/lib/systemd/linger/$docker_user"
systemctl daemon-reload
systemctl start "user@$(id -u "$docker_user").service"
systemctl --user --machine="$docker_user@.host" start spira-rootless-docker.service
security="$(docker -H "unix://$docker_sock" info --format '{{json .SecurityOptions}}')"
case "$security" in
    *name=rootless*) ;;
    *) echo "round image: the daemon at unix://$docker_sock is not rootless: $security" >&2; exit 1 ;;
esac
bash -s -- "$tree" "${SPIRA_TEMPLATE_HOST_ADDR:-}" "$toolchain" "$cache_home" "${SPIRA_TEMPLATE_COMPONENTS:-}" < "$tree/round-vm/src/template.sh"
# template.sh removes its work dir, which may be ours: cargo install needs a cwd that exists.
cd /
env_bin="$(readlink -f "${HOME:-/root}/spira-env")/bin"
for t in node npm npx; do ln -sfn "$env_bin/$t" "/usr/local/bin/$t"; done
nextest=0.9.148
for d in $foreign; do
    v="$(sed -n 's/^NEXTEST_VERSION=//p' "$d/deploy/runner-deps.sh" | head -1)"
    [ -z "$v" ] || nextest="$v"
done
export PATH="$cache_home/bin:$PATH"
export CARGO_HOME="$cache_home" RUSTUP_HOME="$cache_home/rustup"
cargo install --locked cargo-nextest --version "$nextest"
ln -sfn "$cache_home/bin/cargo-nextest" /usr/local/bin/cargo-nextest
llvm_cov=0.6.16
cargo install --locked cargo-llvm-cov --version "$llvm_cov"
ln -sfn "$cache_home/bin/cargo-llvm-cov" /usr/local/bin/cargo-llvm-cov
rustup component add llvm-tools --toolchain "$toolchain"
for d in $foreign; do bash "$d/deploy/runner-deps.sh" --check; done
find /usr/local/bin -mindepth 1 -maxdepth 1 | sort > /etc/spira-round-image-entries
printf 'CARGO_HOME=%s\n' "$cache_home" > /etc/spira-round-ami.env
[ -z "${SPIRA_RECIPE_SHA:-}" ] || printf '%s\n' "$SPIRA_RECIPE_SHA" > /etc/spira-round-recipe-sha
# The snapshot copies every block written, deleted or not, until it is discarded.
printf 'image-bytes used / %s\n' "$(df -B1 --output=used / | tail -n 1 | tr -d ' ')"
for d in /nix /var/lib/containers "$docker_home" "$cache_home" /root/.rustup /tmp; do
    [ ! -e "$d" ] || du -sxB1 "$d" | sed 's/^/image-bytes /'
done
sync
if ! trimmed="$(fstrim -v / 2>&1)"; then
    # A template disk without discard costs time, not a broken image; any other failure stops the setup.
    case "$trimmed" in
        *"discard operation is not supported"*) ;;
        *) echo "$trimmed" >&2; exit 1 ;;
    esac
fi
echo "image-bytes $trimmed"
