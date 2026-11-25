#!/usr/bin/env bash
# The sample's prepare hook: applies, in file name order, every migration file the
# database does not record, each in one transaction together with its record (which
# takes the time of the insert, so prepared copies differ in that column), as the
# application's role so the new objects belong to it. A recorded file is never
# re-applied, whatever its sha256. The first error stops the hook (exit non-zero).
# Prints "result applied=N".
set -euo pipefail
recorded=$("$PSQL" -XAtq -c "SELECT script FROM demo_ledger")
applied=0
for f in "$APP_DIR"/migrations/*.sql; do
  name=$(basename "$f")
  grep -qxF "$name" <<<"$recorded" && continue
  sum=$(sha256sum "$f" | cut -c1-64)
  { echo "SET ROLE app;"; cat "$f"; echo ";"
    echo "INSERT INTO demo_ledger (script, digest) VALUES ('$name', '$sum');"
  } | "$PSQL" -X -q -v ON_ERROR_STOP=1 --single-transaction -f - > /dev/null
  applied=$((applied + 1))
done
echo "result applied=$applied"
