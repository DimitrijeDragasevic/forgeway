#!/usr/bin/env bash
# Looks for a subject application's names in files, in the slice, or in a range of
# commits.
#
#   leak-check.sh [--exclude DIR]... NAMES_DIR files PATH...   these files and directories
#   leak-check.sh [--exclude DIR]... NAMES_DIR tree [PATH]...   the slice's files, tracked and
#                                                              untracked, results/ and PATHs
#   leak-check.sh [--exclude DIR]... NAMES_DIR range BASE..TIP every commit in the range:
#                                                              author and committer, message,
#                                                              and every diff as text (binary
#                                                              files and merges included);
#                                                              prints how many commits it
#                                                              read and fails on none
#
# NAMES_DIR holds the lists the VM wrote for one run (mf.py write_names):
#   catalog.txt  every name the restored database defines
#   profile.txt  the segments of every path the profile requests
#   private.txt  the profile's private_names
#   allow.txt    the profile's leak_allow
#   manifest.txt each list's line count and sha256, as the VM computed them
# The copies must match the manifest, which must name each list once, or the check fails
# before scanning; a folder without a manifest (put together by hand) fails too.
#
# The rule. Text and names are compared after lower-casing and removing "_" and "-".
#   A private name is always checked and is found as a whole token (a run of letters,
#   digits, "_" and "-").
#   A catalog name or path segment is checked when it has at least 4 characters, is
#   not an English word or the plural of one (in /usr/share/dict/words, as it is or
#   without a trailing "s" or "es") and is not on the allow list (compared the same
#   way); it is found anywhere,
#   inside other letters too.
# --exclude skips files under DIR: the sample's own profile and application, which
# define the names they use. Nothing else is skipped; a file that cannot be read fails
# the check.
# Before scanning, a self-test plants a checked name inside other letters, in upper
# case, and a private name as a token, and must find each exactly once, and nothing
# in a line of English words.
#
# Prints counts only. Each hit goes to stderr as file:line and the list and line of
# the name, never the name. Exits 1 on any hit, unreadable file, list mismatch or
# failed self-test.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
EXCLUDES=()
while [[ ${1:-} == --exclude ]]; do
  EXCLUDES+=("$(cd "$2" && pwd -P)"); shift 2
done
NAMES=${1:?usage: leak-check.sh [--exclude DIR]... NAMES_DIR files PATH...|tree|range BASE..TIP}
MODE=${2:?mode}
shift 2
DICT=/usr/share/dict/words
[[ -r $DICT ]] || { echo "leak check: no dictionary" >&2; exit 1; }

for f in catalog profile private allow; do
  [[ -r $NAMES/$f.txt ]] || { echo "leak check: a names list is missing" >&2; exit 1; }
done
# Only a names folder a run wrote is accepted: its manifest names each of the four
# lists once, with the count and hash the copy must have.
if [[ ! -r $NAMES/manifest.txt ]]; then
  echo "names lists: no manifest; use the names folder of a run (<run folder>/vm/names)"; exit 1
fi
listed=$(awk '{ print $1 }' "$NAMES/manifest.txt" | LC_ALL=C sort | tr '\n' ' ')
if [[ $listed != "allow.txt catalog.txt private.txt profile.txt " ]]; then
  echo "names lists: the manifest does not name each list once"; exit 1
fi
while read -r fname count sum; do
  have_count=$(grep -c '' "$NAMES/$fname" || true)
  have_sum=$(shasum -a 256 "$NAMES/$fname" | cut -c1-64)
  if [[ $have_count != "$count" || $have_sum != "$sum" ]]; then
    echo "names lists: do not match the machine's manifest"; exit 1
  fi
done < "$NAMES/manifest.txt"
echo "names lists: match the machine's manifest"

work=$(mktemp -d "${TMPDIR:-/tmp}/mf-leak.XXXXXX")
trap 'rm -rf "$work"' EXIT
list=$work/files
case $MODE in
  files)
    (($#)) || { echo "leak check: files needs paths" >&2; exit 2; }
    for p in "$@"; do
      if [[ -d $p ]]; then find "$p" -type f -print0; else printf '%s\0' "$p"; fi
    done > "$list"
    ;;
  tree)
    { git -C "$HERE" ls-files -z --cached --others --exclude-standard -- . | while IFS= read -r -d '' f; do printf '%s\0' "$HERE/$f"; done
      [[ -d $HERE/results ]] && find "$HERE/results" -type f -print0
      for p in "$@"; do
        if [[ -d $p ]]; then find "$p" -type f -print0; else printf '%s\0' "$p"; fi
      done
    } > "$list"
    ;;
  range)
    [[ ${1:-} == *..* ]] || { echo "leak check: range needs BASE..TIP" >&2; exit 2; }
    top=$(git -C "$HERE" rev-parse --show-toplevel)
    commits=$(git -C "$top" rev-list --count "$1") || { echo "leak check: reading the range failed" >&2; exit 1; }
    echo "commits read: $commits"
    # An empty range passes nothing: on main after a merge, BASE..HEAD with the default
    # base holds no commit.
    ((commits > 0)) || { echo "leak check: the range holds no commit; name the base (BASE..TIP)" >&2; exit 1; }
    # Who made each commit, the message, and every diff as text (binary files too, and a
    # merge's own changes).
    git -C "$top" log -p --cc --text --no-color --no-ext-diff --no-mailmap \
      --format='commit %H%nauthor %an <%ae>%ncommitter %cn <%ce>%n%B' "$1" > "$work/range.txt" \
      || { echo "leak check: reading the range failed" >&2; exit 1; }
    printf 'range\0%s\0' "$top" > "$list"
    ;;
  *) echo "leak check: unknown mode" >&2; exit 2 ;;
esac

perl -e '
  use strict; use warnings;
  use Cwd qw(realpath);
  my ($names, $dict, $list, $work, @excl) = @ARGV;
  sub norm { my $s = lc shift; $s =~ s/[_-]//g; return $s }
  my %dict;
  open my $d, "<", $dict or die; while (<$d>) { chomp; $dict{lc $_} = 1 } close $d;
  my %allow;
  open my $al, "<", "$names/allow.txt" or die; while (<$al>) { chomp; $allow{norm($_)} = 1 if length } close $al;
  my (%sub, %tok, %stat, $plant_sub, $plant_tok);
  for my $kind ("catalog", "profile", "private") {
    open my $f, "<", "$names/$kind.txt" or die;
    my $n = 0;
    while (my $name = <$f>) {
      chomp $name; $n++;
      next unless length $name;
      $stat{$kind}{all}++;
      my $l = lc $name;
      if ($kind eq "private") {
        my $k = norm($name);
        next unless length $k;
        $tok{$k} //= "$kind#$n"; $stat{$kind}{checked}++;
        $plant_tok //= $name;
        next;
      }
      my $english = $dict{$l} || ($l =~ /^(.+?)(?:es|s)$/ && $dict{$1});
      next if length($l) < 4 || $english || $allow{norm($name)};
      my $k = norm($name);
      next if length($k) < 4;
      $sub{$k} //= "$kind#$n"; $stat{$kind}{checked}++;
      $plant_sub //= $name;
    }
    close $f;
  }
  my $alt = %sub ? join("|", map { quotemeta } sort { length($b) <=> length($a) } keys %sub) : undef;
  my $re = defined $alt ? qr/($alt)/ : undef;
  sub scan_line {
    my ($line, $where, $hits) = @_;
    if ($re) {
      my $n = norm($line);
      while ($n =~ /$re/g) { push @$hits, "$where $sub{$1}" }
    }
    if (%tok) {
      while ($line =~ /([A-Za-z0-9_-]+)/g) {
        my $t = $tok{norm($1)};
        push @$hits, "$where $t" if defined $t;
      }
    }
  }
  # Self-test.
  my $ok = ($plant_sub || $plant_tok) ? 1 : 0;
  if ($plant_sub) {
    my @h; scan_line("before qq" . uc($plant_sub) . "zz after\n", "selftest", \@h); $ok = 0 unless @h == 1;
  }
  if ($plant_tok) {
    my @h; scan_line("before $plant_tok after\n", "selftest", \@h); $ok = 0 unless @h >= 1;
  }
  { my @h; scan_line("the quick brown fox jumps over the lazy dog\n", "selftest", \@h); $ok = 0 if @h; }
  # Scan.
  local $/ = "\0";
  open my $fl, "<", $list or die;
  my @paths = <$fl>; close $fl;
  chomp @paths;
  $/ = "\n";
  my ($scanned, $unreadable, $excluded, @hits) = (0, 0, 0);
  if (@paths && $paths[0] eq "range") {
    my $top = $paths[1];
    my @rel = map { my $x = $_; (index($x, "$top/") == 0) ? substr($x, length($top) + 1) . "/" : () } @excl;
    open my $fh, "<", "$work/range.txt" or die;
    my ($ln, $file, $skip) = (0, "", 0);
    while (my $line = <$fh>) {
      $ln++;
      if ($line =~ m{^diff --git a/(\S+) b/(\S+)}) {
        my ($pa, $pb) = ($1, $2); $file = $pb; $skip = grep { index($pa, $_) == 0 || index($pb, $_) == 0 } @rel;
        $scanned++;
      } elsif ($line =~ m{^diff --(?:cc|combined) (\S+)}) {
        my $p = $1; $file = $p; $skip = grep { index($p, $_) == 0 } @rel;
        $scanned++;
      } elsif ($line =~ /^commit [0-9a-f]{40}$/) {
        $skip = 0;
      }
      next if $skip;
      scan_line($line, "range:$ln", \@hits);
    }
    close $fh;
  } else {
    my %seen;
    for my $p (@paths) {
      my $r = realpath($p);
      if (!defined $r || !-f $r || !-r $r) { $unreadable++; print STDERR "unreadable: $p\n"; next }
      next if $seen{$r}++;
      if (grep { index($r, "$_/") == 0 } @excl) { $excluded++; next }
      open my $fh, "<", $r or do { $unreadable++; next };
      my $ln = 0;
      while (my $line = <$fh>) { $ln++; scan_line($line, "$p:$ln", \@hits) }
      close $fh;
      $scanned++;
    }
    printf "files excluded as the profile'"'"'s own: %d\n", $excluded;
    printf "unreadable files: %d\n", $unreadable;
  }
  for my $kind ("catalog", "profile", "private") {
    printf "%s names: %d, of which %d checked\n",
      { catalog => "database catalog", profile => "profile path segment", private => "private" }->{$kind},
      $stat{$kind}{all} // 0, $stat{$kind}{checked} // 0;
  }
  printf "%s scanned: %d\n", (@paths && $paths[0] eq "range") ? "file diffs" : "files", $scanned;
  printf "hits: %d\n", scalar @hits;
  printf "self-test: %s\n", $ok ? "passed" : "FAILED";
  print STDERR "$_\n" for @hits;
  exit((@hits || !$ok || $unreadable) ? 1 : 0);
' "$NAMES" "$DICT" "$list" "$work" "${EXCLUDES[@]+"${EXCLUDES[@]}"}"
