#!/bin/bash
# A stage B microVM's init, run by /sbin/mf-fc-boot as its first process from the
# configuration drive (mounted at /mnt/mf-cfg, read-only). The drive holds: env (the
# application's environment, NUL-separated), argv (the server's command, NUL-separated:
# stage_b.server_command, as every stage B server runs), app_dir (the application's
# folder, as on the machine), role (fc or fc_both), pgbin (PostgreSQL's programs) and
# diagnostics (1 or 0: the procstate loop below) beside this script, nsfwd.py, nouring.py and procstate.py. Mounts the application's drive (/dev/vdc)
# as the application's live folder and, for fc_both, the database's drive (/dev/vdd) and
# starts its server; relays the microVM's address on port 3080 to the application,
# starts the server and writes to the console how the server's tree runs. The microVM
# has its link's address only and no route: its database (fc) is the namespace's end of
# the link. Stays as the first process for as long as the application or the relay
# runs; when it ends, the kernel stops.
set -uo pipefail
export PATH=/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
# No core dumps: the database and the application inherit this.
ulimit -c 0
cfg=/mnt/mf-cfg
mount -t tmpfs -o mode=0755 tmpfs /run
mount -t tmpfs -o mode=1777 tmpfs /tmp
mkdir -p /dev/shm && mount -t tmpfs -o mode=1777 tmpfs /dev/shm
ip link set lo up
ip addr add 172.16.0.2/30 dev eth0
ip link set eth0 up
app_dir=$(cat "$cfg/app_dir")
role=$(cat "$cfg/role")
pgbin=$(cat "$cfg/pgbin")
home=$(cat "$cfg/home")
tmp=$(cat "$cfg/tmp")
mkdir -p "$app_dir/live" "$home" "$tmp"
mount /dev/vdc "$app_dir/live"
chown mfapp:mfapp "$home" "$tmp"
if [[ $role == fc_both ]]; then
  mount /dev/vdd /mnt/mf-pg
  chmod 0755 /mnt/mf-pg
  install -d -o postgres -g postgres -m 2775 /run/mf-pg
  runuser -u postgres -- "$pgbin/pg_ctl" -D /mnt/mf-pg/pgdata -l /run/mf-pg/postgres.log -w -t 300 start
fi
python3 -I "$cfg/nsfwd.py" - 172.16.0.2:3080 127.0.0.1:3000 >/dev/null &
env=()
while IFS= read -r -d '' kv; do env+=("$kv"); done < "$cfg/env"
argv=()
while IFS= read -r -d '' a; do argv+=("$a"); done < "$cfg/argv"
cd "$app_dir/live" || exit 1
env -i "${env[@]}" "${argv[@]}" &
server=$!
# Once the application listens, one console line says how the server's tree runs
# (nouring.py --report); the reporter then stays, so that its end does not end the wait
# below.
(
  until { exec 3<>/dev/tcp/127.0.0.1/3000; } 2>/dev/null; do sleep 0.2; done
  exec 3>&-
  python3 -I "$cfg/nouring.py" --report mfapp "$server"
  exec sleep infinity
) &
# With diagnostics 1 (a quick run), every 2 s one console line of counts (procstate.py):
# the states of the application's processes and of the sockets toward the database's
# port, as the microVM sees them, for stage B to read when a sign-in through it fails.
# Should the loop end, the sleep stays. A full run starts no loop: its microVMs, and so
# their snapshots, hold no diagnostics.
if [[ $(cat "$cfg/diagnostics" 2>/dev/null) == 1 ]]; then
  (
    python3 -I "$cfg/procstate.py" --loop mfapp 5432 2
    exec sleep infinity
  ) &
fi
wait -n
