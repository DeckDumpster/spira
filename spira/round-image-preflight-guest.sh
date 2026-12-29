#!/bin/bash
#
# round-image-preflight-guest.sh — inside the throwaway base-OS container: run the image
# setup through the entry the real builds use. $1 toolchain.
# Like the real build (the Proxmox setup_command), it passes ami-setup.sh no
# foreign checkouts: a foreign repo's own dependency check is not the image's (sp-hyfjgl).
#
# Only what a container cannot do is replaced: systemd units, the nix daemon install, testenv's
# nested image build, the prune of that nested store and the root trim. Every cargo and rustup
# step runs for real. The one install the image already carries ($SPIRA_PREFLIGHT_INSTALLED) is
# not run again.

# covers: spira/round-image-preflight.sh spira/round-image-preflight-guest.sh
set -euo pipefail
toolchain="$1"
export DEBIAN_FRONTEND=noninteractive
echo "@stage begin $(date +%s)"
# Stage marks for the host's stage seconds: the first rustup and the first cargo process.
(
    seen=""
    while :; do
        for want in rustup cargo; do
            case " $seen " in *" $want "*) continue ;; esac
            if grep -qx "$want" /proc/[0-9]*/comm 2>/dev/null; then seen="$seen $want"; echo "@stage $want $(date +%s)"; fi
        done
        case " $seen " in *" cargo "*) break ;; esac
        sleep 1
    done
) &
# Unpacked with fresh mtimes: the target cache is shared across branches, and cargo would otherwise
# keep an artifact another branch built from newer-dated, different source.
rm -rf /root/tree && mkdir -p /root/tree && tar --null -C /src -T /tree.list -cf - | tar -C /root/tree -mxf -

mkdir -p /etc/systemd/system /cache/toolchains /root/.cargo/rustup
ln -sfn /cache/registry /root/.cargo/registry
ln -sfn /cache/toolchains /root/.cargo/rustup/toolchains
mkdir -p /cache/toolchains/.rustup-tmp && ln -sfn /cache/toolchains/.rustup-tmp /root/.cargo/rustup/tmp
export CARGO_TARGET_DIR=/cache/target
# testenv finds its harness above its own binary, and the cached target is not under the tree
# (sp-0aqtny). The real template builds into the tree's own target, so template.sh needs none.
export SPIRA_TESTENV_HARNESS=/root/tree

printf '#!/bin/sh\nexit 0\n' > /usr/local/bin/systemctl
printf '#!/bin/sh\nexit 0\n' > /usr/local/bin/fstrim
cat > /usr/local/bin/podman <<'SHIM'
#!/bin/sh
case "$1 $2" in
    "image exists") exit 0 ;;
    "images "*|"images ") exit 0 ;;
    "image prune") exit 0 ;;
esac
exec /usr/bin/podman "$@"
SHIM
# No daemon runs here, so the recipe's check of the one it started is answered for it.
printf '#!/bin/sh\necho "[\\"name=rootless\\"]"\n' > /usr/local/bin/docker
if [ -n "${SPIRA_PREFLIGHT_INSTALLED:-}" ]; then
    cat > /usr/local/bin/apt-get <<'APT'
#!/bin/sh
set -f
[ "apt-get $*" != "$(echo $SPIRA_PREFLIGHT_INSTALLED)" ] || { echo "preflight: these packages are in the cached image"; exit 0; }
exec "${SPIRA_PREFLIGHT_APT:-/usr/bin/apt-get}" "$@"
APT
    chmod +x /usr/local/bin/apt-get
fi
mkdir -p /etc/systemd/user
chmod +x /usr/local/bin/systemctl /usr/local/bin/fstrim /usr/local/bin/podman /usr/local/bin/docker

nix_bin=/nix/var/nix/profiles/default/bin
mkdir -p "$nix_bin"
cat > "$nix_bin/nix" <<'SHIM'
#!/bin/sh
out=""
while [ $# -gt 0 ]; do [ "$1" = -o ] && out="$2"; shift; done
store=/nix-preflight-env; mkdir -p "$store/bin"
printf '#!/bin/sh\n[ "$1" = --stop-server ] && exit 0\nexec "$@"\n' > "$store/bin/sccache"
for t in node npm npx; do printf '#!/bin/sh\nexit 0\n' > "$store/bin/$t"; done
chmod +x "$store"/bin/*
[ -z "$out" ] || ln -sfn "$store" "$out"
SHIM
chmod +x "$nix_bin/nix"

cd /root/tree
# The container image's own apt hook deletes downloaded .debs mid-install; the real build has none.
rm -f /etc/apt/apt.conf.d/docker-clean
bash -x round-vm/ami-setup.sh /root/tree "$toolchain" /root/.cargo

# Names the recipe's cargo commands pass to -p must each resolve to exactly one package.
export PATH="/root/.cargo/bin:$PATH"
cd /src
for n in $(grep -o -- 'cargo [a-z]* [^|]*' round-vm/src/template.sh | grep -o -- '-p [A-Za-z0-9_-]*' | cut -d' ' -f2 | sort -u); do
    set -x; cargo pkgid --locked -p "$n" >/dev/null; { set +x; } 2>/dev/null
done
