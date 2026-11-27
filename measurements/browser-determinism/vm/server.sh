#!/usr/bin/env bash
# Runs INSIDE the VM: (re)starts the local server detached. Usage: server.sh start|stop
export PATH=/usr/local/bin:$PATH
cd "$HOME/bd" || exit 1
PIDF=/tmp/bd-server.pid
if [ -f $PIDF ]; then kill "$(cat $PIDF)" 2>/dev/null; rm -f $PIDF; fi
[ "${1:-start}" = stop ] && exit 0
setsid node site/server.js > /tmp/bd-server.log 2>&1 < /dev/null &
echo $! > $PIDF
for _ in $(seq 1 50); do curl -fs -o /dev/null http://127.0.0.1:8765/static.html && exit 0; sleep 0.1; done
echo "server did not start" >&2; exit 1
