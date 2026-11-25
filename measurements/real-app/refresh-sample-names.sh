#!/usr/bin/env bash
# Rewrites sample/profile/leak-names.txt from the names lists a run of the sample wrote.
#
#   ./refresh-sample-names.sh RUN_FOLDER
#
# RUN_FOLDER is the run's private folder, .runs/<run id>. It is refused unless it is a run
# of this directory's own sample profile, as the profile is now (its folder is in .runs,
# and the profile's sha256 in its host.txt is that of sample/profile); unless the run was
# accepted or rejected only for sample_names_changed; and unless its names lists match
# the manifest the stage wrote with them. Prints counts only, never a name.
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
recorded=$(sed -n "s/^sha256 over the profile's files: //p" "$RUN/out/host.txt" 2>/dev/null || true)
[[ -n $recorded && $recorded == "$(tree_hash "$PROFILE")" ]] \
  || refuse "not a run of this directory's sample profile as it is now"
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
{
  cat <<'EOF'
# The sample's names as a run of the sample wrote them (vm/names): one "LIST HEX" per
# line, LIST one of catalog, profile, private, allow, HEX the name's bytes in
# hexadecimal. Written only by refresh-sample-names.sh, from a run of this profile;
# run.sh rejects a run of the sample whose lists differ (sample_names_changed).
# tests/faults.sh decodes them to scan the slice offline. They are encoded so that no
# scan reads them as text: the commit check scans this folder with another application's names.
EOF
  for l in $NAMES_LISTS; do perl -lne 'BEGIN { $k = shift @ARGV } print "$k ", unpack("H*", $_)' "$l" "$names/$l.txt"; done
} > "$tmp"
[[ -z $(names_differ "$names" "$tmp") ]] || refuse "the encoded file does not decode to the run's lists"
chmod 644 "$tmp"
mv "$tmp" "$FILE"
trap - EXIT
counts=''
for l in $NAMES_LISTS; do counts+=" $l $(decode_names "$FILE" "$l" | grep -c '' || true),"; done
echo "sample/profile/leak-names.txt refreshed:${counts%,}; commit it with the change to the sample"
