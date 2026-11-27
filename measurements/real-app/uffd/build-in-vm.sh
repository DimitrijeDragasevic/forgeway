#!/usr/bin/env bash
# Builds the uffd handler inside build.sh's throwaway VM, as root. IN holds what build.sh
# copied in: Firecracker's source tarball, no-populate.patch and Cargo.toml (and
# Cargo.lock when the slice has one). The handler and the Cargo.lock it was built with
# land in /build/out. Lines starting "MFU " are the build's summary.
# usage: build-in-vm.sh IN
set -euo pipefail
IN=${1:?usage: build-in-vm.sh IN}
FC_VERSION=v1.18.0
FC_SRC_SHA256=89f02fe6867edcf0a0154305d5533a611e48eaa99ba11d24aa2f076492bef615
RUST_VERSION=1.97.0
RUST_TRIPLE=aarch64-unknown-linux-gnu
RUST_URL=https://static.rust-lang.org/dist/rust-$RUST_VERSION-$RUST_TRIPLE.tar.xz
RUST_SHA256=4c88fe30a748a8853c19f4e8876a64b32005bc4cbcde48e93732d06a430e808a
B=/build
EX=firecracker-${FC_VERSION#v}/src/firecracker/examples/uffd

echo "$FC_SRC_SHA256  $IN/fc.tar.gz" | sha256sum -c - >/dev/null
echo "MFU source tarball sha256 ok"

export DEBIAN_FRONTEND=noninteractive
apt-get update -q >/dev/null
# bindgen (userfaultfd-sys's build script) needs libclang and the kernel's headers.
apt-get install -y -q --no-install-recommends ca-certificates curl xz-utils patch gcc libc6-dev \
  clang libclang-dev linux-libc-dev >/dev/null
echo "MFU apt packages installed"

rm -rf "$B"; mkdir -p "$B/dl" "$B/src/src" "$B/out"
curl -fsSL -o "$B/dl/rust.tar.xz" "$RUST_URL"
echo "$RUST_SHA256  $B/dl/rust.tar.xz" | sha256sum -c - >/dev/null
echo "MFU rust $RUST_VERSION tarball sha256 ok"
tar -C "$B/dl" -xJf "$B/dl/rust.tar.xz"
"$B/dl/rust-$RUST_VERSION-$RUST_TRIPLE/install.sh" --prefix="$B/rust" \
  --components=rustc,cargo,rust-std-$RUST_TRIPLE >/dev/null
export PATH=$B/rust/bin:$PATH CARGO_HOME=$B/cargo
[[ $(rustc --version) == "rustc $RUST_VERSION "* ]]
echo "MFU $(rustc --version | cut -d' ' -f1-2) and $(cargo --version | cut -d' ' -f1-2)"

# The crate: upstream's two files, the patch, and the slice's Cargo.toml. Without a
# Cargo.lock of the slice's, upstream's workspace lock seeds the resolution, so that
# every package keeps upstream's locked version and the unused ones are dropped.
for f in on_demand_handler.rs uffd_utils.rs; do tar -xzf "$IN/fc.tar.gz" -O "$EX/$f" > "$B/src/src/$f"; done
patch -s -d "$B/src/src" -p1 < "$IN/no-populate.patch"
cp "$IN/Cargo.toml" "$B/src/Cargo.toml"
tar -xzf "$IN/fc.tar.gz" -O "firecracker-${FC_VERSION#v}/Cargo.lock" > "$B/upstream.lock"
if [[ -e $IN/Cargo.lock ]]; then cp "$IN/Cargo.lock" "$B/src/Cargo.lock"; else
  cp "$B/upstream.lock" "$B/src/Cargo.lock"
  (cd "$B/src" && cargo fetch -q)
fi
# Every locked package at a version upstream's lock has; one upstream does not lock at
# all is listed (its name is a public crate's) and allowed, one at another version fails.
pairs() { awk '/^name = /{n=$3} /^version = / && n {print n, $3}' "$1" | tr -d '"'; }   # not the lock's own version
pairs "$B/upstream.lock" > "$B/upstream.pairs"
off=0 new=0
while read -r name version; do
  grep -qxF "$name $version" "$B/upstream.pairs" && continue
  if grep -q "^$name " "$B/upstream.pairs"; then off=$((off + 1)); echo "MFU other version: $name $version"
  else new=$((new + 1)); echo "MFU not in upstream's lock: $name $version"; fi
done < <(pairs "$B/src/Cargo.lock" | grep -v '^mf-uffd-handler ')
echo "MFU locked packages $(grep -c '^name = ' "$B/src/Cargo.lock"), at another version than upstream's $off, not in upstream's lock $new"
((off == 0))

mkdir -p "$B/src/.cargo"
(cd "$B/src" && cargo vendor -q --locked "$B/vendor" > .cargo/config.toml)
(cd "$B/src" && cargo build -q --release --offline --locked)
cp "$B/src/target/release/mf-uffd-handler" "$B/src/Cargo.lock" "$B/out/"
chmod -R a+rX "$B/out"
echo "MFU handler sha256 $(sha256sum "$B/out/mf-uffd-handler" | cut -d' ' -f1)"
echo "MFU Cargo.lock sha256 $(sha256sum "$B/out/Cargo.lock" | cut -d' ' -f1)"
