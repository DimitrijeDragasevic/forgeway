#!/usr/bin/env bash
# Checks text against the fixed vocabulary of what the harness writes (vocabulary.txt).
#
#   vocab-check.sh files PATH...   every file under PATH; exit 1 if any word is outside
#   vocab-check.sh filter          standard input to standard output, replacing each line
#                                  with a word outside the vocabulary by "[line withheld]"
#
# A word is a run of letters, compared in lower case. Single letters, numbers, units in
# the vocabulary and hexadecimal runs of 16 or more characters (hashes) pass. "files"
# prints counts only; each offending place goes to stderr as file:line and the word's
# length, never the word.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
VOCAB=$HERE/vocabulary.txt
MODE=${1:?usage: vocab-check.sh files PATH...|filter}
shift
paths=()
if [[ $MODE == files ]]; then
  (($#)) || { echo "vocabulary check: files needs paths" >&2; exit 2; }
  for p in "$@"; do
    if [[ -d $p ]]; then while IFS= read -r -d '' f; do paths+=("$f"); done < <(find "$p" -type f -print0 | LC_ALL=C sort -z)
    else paths+=("$p"); fi
  done
elif [[ $MODE != filter ]]; then
  echo "vocabulary check: unknown mode" >&2; exit 2
fi
perl -e '
  use strict; use warnings;
  my ($vocab, $mode, @paths) = @ARGV;
  my %ok;
  open my $v, "<", $vocab or die "no vocabulary\n";
  while (<$v>) { chomp; next if /^#/ || !length; $ok{lc $_} = 1 }
  close $v;
  sub bad_words {
    my $line = shift;
    $line =~ s/(?<![A-Za-z0-9])[0-9A-Fa-f]{16,}(?![A-Za-z0-9])//g;
    my @bad;
    while ($line =~ /([A-Za-z]+)/g) {
      my $w = lc $1;
      push @bad, $w unless length($w) == 1 || $ok{$w};
    }
    return @bad;
  }
  if ($mode eq "filter") {
    $| = 1;
    while (my $line = <STDIN>) { print bad_words($line) ? "[line withheld]\n" : $line }
    exit 0;
  }
  my ($files, $words, $unreadable) = (0, 0, 0);
  for my $p (@paths) {
    open my $fh, "<", $p or do { $unreadable++; print STDERR "unreadable: $p\n"; next };
    $files++;
    my $ln = 0;
    while (my $line = <$fh>) {
      $ln++;
      for my $w (bad_words($line)) { $words++; print STDERR "$p:$ln length " . length($w) . "\n" }
    }
    close $fh;
  }
  print "files checked: $files\nunreadable files: $unreadable\nwords outside the vocabulary: $words\n";
  exit(($words || $unreadable || !$files) ? 1 : 0);
' "$VOCAB" "$MODE" "${paths[@]+"${paths[@]}"}"
