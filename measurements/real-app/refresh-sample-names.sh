#!/usr/bin/env bash
# Rewrites sample/profile/leak-names.txt from the names lists a run of the sample wrote.
#
#   ./refresh-sample-names.sh RUN_FOLDER
#
# RUN_FOLDER is the run's private folder, .runs/<run id>. It is refused unless it is a run
# of this directory's own sample, as the sample is now: its folder is in .runs, and
# run.sh took its profile for the sample's (by the profile's path, as for the names
# comparison) and recorded sample/profile and sample/app in its sample.txt as they are
# now; unless the run was accepted or rejected only for sample_names_changed; and unless
# its names lists match the manifest the stage wrote with them. The file is written by
# encode_names (lib.sh), which is what a run of the sample compares it with. Prints
# counts only, never a name.
set -euo pipefail

SLICE=$(cd "$(dirname "$0")" && pwd -P)
# shellcheck source=lib.sh
. "$SLICE/lib.sh"
PROFILE=$SLICE/sample/profile
FILE=$PROFILE/leak-names.txt
refuse() { echo "refresh-sample-names: refusing: $*" >&2; exit 1; }

(($# == 1)) || { echo "usage: $0 RUN_FOLDER" >&2; exit 2; }
[[ -d $1 ]] || refuse "no such folder"
RUN=$(cd "$1" && pwd -P)
[[ $(dirname "$RUN") == "$SLICE/.runs" ]] || refuse "not a run of this directory's sample (its folder is not in .runs)"
[[ -f $RUN/sample.txt ]] || refuse "not a run of this directory's sample (run.sh did not take its profile for the sample's)"
[[ $(cat "$RUN/sample.txt") == "$(sample_identity)" ]] \
  || refuse "not a run of this directory's sample as it is now (sample/profile and sample/app)"
acceptance=$(cat "$RUN/acceptance.txt" 2>/dev/null || true)
[[ $acceptance == accepted || $acceptance == $'rejected:\n  sample_names_changed' ]] \
  || refuse "the run was not accepted, or was rejected for a reason other than sample_names_changed"
names=$RUN/vm/names
for l in $NAMES_LISTS; do
  [[ -f $names/$l.txt ]] || refuse "the run has no $l list"
  want=$(awk -v f="$l.txt" '$1 == f { print $2, $3 }' "$names/manifest.txt" 2>/dev/null || true)
  [[ -n $want && $want == "$(grep -c '' "$names/$l.txt") $(shasum -a 256 "$names/$l.txt" | cut -c1-64)" ]] \
    || refuse "the run's $l list does not match its manifest"
done

tmp=$(mktemp "$PROFILE/.leak-names.XXXXXX")
trap 'rm -f "$tmp"' EXIT
encode_names "$names" > "$tmp"
[[ -z $(names_differ "$names" "$tmp") ]] || refuse "the encoded file does not decode to the run's lists"
chmod 644 "$tmp"
mv "$tmp" "$FILE"
trap - EXIT
counts=''
for l in $NAMES_LISTS; do counts+=" $l $(decode_names "$FILE" "$l" | grep -c '' || true),"; done
echo "sample/profile/leak-names.txt refreshed:${counts%,}; commit it with the change to the sample"
