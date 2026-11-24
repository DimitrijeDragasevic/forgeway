#!/usr/bin/env bash
# The sample's schema check: compares the migrations the database records
# (demo_ledger: script, sha256 of the file, time applied) with the files in the application's
# migrations/ directory. Run by the harness as postgres with APP_DIR, PSQL and PG* set.
# Prints one "result key=count" line per key the harness knows; exits 0 when it ran,
# whatever it found (the harness compares the counts with the profile's).
#   files                  migration files in the source
#   recorded               migrations the database records
#   matching               recorded with the file's sha256
#   differing              recorded with another sha256
#   unrecorded             files the database does not record
#   recorded_without_file  recorded, with no such file
#   out_of_order           unrecorded files that sort before the last recorded file
set -euo pipefail
recorded=$("$PSQL" -XAtq -F ' ' -c "SELECT script, digest FROM demo_ledger ORDER BY 1")
last=$(awk 'END { print $1 }' <<<"$recorded")
files=0 matching=0 differing=0 unrecorded=0 out_of_order=0
for f in "$APP_DIR"/migrations/*.sql; do
  name=$(basename "$f")
  sum=$(sha256sum "$f" | cut -c1-64)
  files=$((files + 1))
  have=$(awk -v n="$name" '$1 == n { print $2 }' <<<"$recorded")
  if [[ -z $have ]]; then
    unrecorded=$((unrecorded + 1))
    [[ -n $last && $name < $last ]] && out_of_order=$((out_of_order + 1))
  elif [[ $have == "$sum" ]]; then matching=$((matching + 1))
  else differing=$((differing + 1)); fi
done
n_recorded=$(grep -c . <<<"$recorded" || true)
no_file=0
while read -r name _; do
  [[ -n $name && ! -e $APP_DIR/migrations/$name ]] && no_file=$((no_file + 1))
done <<<"$recorded"
echo "result files=$files"
echo "result recorded=$n_recorded"
echo "result matching=$matching"
echo "result differing=$differing"
echo "result unrecorded=$unrecorded"
echo "result recorded_without_file=$no_file"
echo "result out_of_order=$out_of_order"
