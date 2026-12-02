#!/bin/bash
# Stage B's one-time setup, after setup.sh, run as root while the route out is open:
# the PostgreSQL driver slice 1's code uses, CRIU with iptables for its network lock,
# and Firecracker with its kernel at slice 2's pinned versions and hashes, and the
# microVMs' root filesystem, made from this VM's own root (so that the microVMs run the
# same Node and PostgreSQL as stage A). Starts nothing. RUN is run.sh's run, whose own
# folder holds this window's earlier records (appdata.py run RUN).
set -euo pipefail
RUN=${1:?usage: setup-b.sh RUN}
MARK=/var/lib/mf/setup-b-v4
[ -e "$MARK" ] && exit 0
export DEBIAN_FRONTEND=noninteractive
printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d; chmod 755 /usr/sbin/policy-rc.d
trap 'rm -f /usr/sbin/policy-rc.d' EXIT
apt-get update -qq
apt-get install -y -qq python3-psycopg sudo iproute2 criu iptables rsync e2fsprogs >/dev/null
python3 -c 'import psycopg' >/dev/null
criu check >/dev/null

# Firecracker and its guest kernel, slice 2's (measurements/compute-fork/vm/config.sh).
FC_VERSION=v1.18.0
FC_URL=https://github.com/firecracker-microvm/firecracker/releases/download/$FC_VERSION/firecracker-$FC_VERSION-aarch64.tgz
FC_SHA256=2a6130ff0338901ff9d7fbd73ce046c6b1c6123889dc84a34d678aa53bd0c0c2
FC_KERNEL_URL=http://spec.ccfc.min.s3.amazonaws.com/firecracker-ci/v1.15/aarch64/vmlinux-6.1.155
FC_KERNEL_SHA256=e3544b10603acbf3db492cb52e000d22ba202cb4b63b9add027565683e11c591
FC=/opt/mf-fc
mkdir -p "$FC"
tmp=$(mktemp -d)
curl -fsSL -o "$tmp/fc.tgz" "$FC_URL"
echo "$FC_SHA256  $tmp/fc.tgz" | sha256sum -c - >/dev/null
curl -fsSL -o "$tmp/vmlinux" "$FC_KERNEL_URL"
echo "$FC_KERNEL_SHA256  $tmp/vmlinux" | sha256sum -c - >/dev/null
tar -xzf "$tmp/fc.tgz" -C "$tmp"
install -m 0755 "$tmp/release-$FC_VERSION-aarch64/firecracker-$FC_VERSION-aarch64" "$FC/firecracker"
install -m 0644 "$tmp/vmlinux" "$FC/vmlinux"
rm -rf "$tmp"
[[ $("$FC/firecracker" --version) == *"Firecracker $FC_VERSION"* ]]

# The microVMs' root filesystem: this VM's root without its data, caches, logs, crash
# and core dumps, spools, the default database cluster's folder, the browsers, the
# harness and the kernel's modules, with an init that mounts the microVM's configuration
# drive and runs the init.sh on it. It lies on the data disk (btrfs), so that each
# microVM's copy of it is a reflink. It is made only while nothing of a subject
# application but its unchanged installs (under /data, left out) is on disk or running
# (appdata.py, the check net.sh open runs), so that none of its data can be in it.
mountpoint -q /data
if ! python3 -I /opt/mf/appdata.py run "$RUN" >&2; then
  echo "setup-b: refusing to make the microVMs' root filesystem: subject data or a process of it is present" >&2
  exit 1
fi
rm -rf /data/fc
mkdir -p /data/fc/root
rsync -aHAX --one-file-system --numeric-ids \
  --exclude=/data --exclude=/proc --exclude=/sys --exclude=/dev --exclude=/run --exclude=/tmp --exclude=/var/tmp \
  --exclude=/home --exclude=/root --exclude=/boot --exclude=/snap --exclude=/mnt --exclude=/media \
  --exclude=/var/cache/apt --exclude=/var/lib/apt/lists --exclude=/var/log --exclude=/usr/lib/modules \
  --exclude=/usr/lib/firmware --exclude=/usr/share/doc --exclude=/usr/share/man --exclude=/opt/mf-browsers \
  --exclude=/opt/mf-tools --exclude=/opt/mf --exclude=/opt/mf-fc --exclude=/var/lib/mf \
  --exclude=/var/lib/docker --exclude=/var/lib/containerd --exclude=/opt/mf-neon \
  --exclude=/var/lib/postgresql --exclude=/var/lib/systemd/coredump --exclude=/var/crash \
  --exclude=/var/lib/apport/coredump \
  --exclude=/var/spool --exclude=/srv \
  / /data/fc/root/
r=/data/fc/root
mkdir -p "$r/data" "$r/proc" "$r/sys" "$r/dev" "$r/run" "$r/home" "$r/boot" "$r/var/log" \
  "$r/mnt/mf-cfg" "$r/mnt/mf-app" "$r/mnt/mf-pg"
install -d -m 1777 "$r/tmp" "$r/var/tmp"
install -d -m 0700 "$r/root"
cat > "$r/sbin/mf-fc-boot" <<'EOF'
#!/bin/bash
# The first process of a stage B microVM: mounts what the kernel does not, then runs
# the init.sh of the microVM's configuration drive (/dev/vdb).
export PATH=/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev 2>/dev/null
mount -o ro /dev/vdb /mnt/mf-cfg
exec /bin/bash /mnt/mf-cfg/init.sh
EOF
chmod 0755 "$r/sbin/mf-fc-boot"
size_mb=$(( $(du -sm "$r" | cut -f1) * 13 / 10 + 512 ))
mkfs.ext4 -q -F -L mfroot -d "$r" /data/fc/rootfs.ext4 "${size_mb}M"
rm -rf "$r"
test -c /dev/kvm || echo "[setup-b] this VM has no /dev/kvm: stage B reports the microVM methods as unavailable" >&2

mkdir -p "$(dirname "$MARK")"
touch "$MARK"
