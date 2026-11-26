#!/usr/bin/env bash
# Looks for a subject application's names in files, in the slice, or in a range of
# commits.
#
#   leak-check.sh [--exclude DIR]... NAMES_DIR files PATH...   these files and directories
#   leak-check.sh [--exclude DIR]... NAMES_DIR tree [PATH]...   the slice's files, tracked and
#                                                              untracked, results/ and PATHs
#   leak-check.sh [--exclude DIR]... NAMES_DIR range BASE..TIP every commit in the range:
#                                                              author and committer, message,
#                                                              every diff as text (binary
#                                                              files included, no text
#                                                              conversion) and a merge's
#                                                              own changes, a binary file a
#                                                              merge adds or settles read
#                                                              whole; prints how many commits
#                                                              it read and fails on none or
#                                                              when the scan met another
#                                                              number
#
# Every file's path is read as text too. In files and tree mode a path is read from the
# folder named down (a file named on its own: its name; the slice's own files: from the
# slice down), so where that folder sits on the machine is not read. A file reached a
# second time by another path (named on its own and in a folder named, or through a
# link) has that path read too; its content is read once. A symbolic link is listed like
# a file and not followed as a folder: its own path and its text (the path it points to,
# which is what git stores for it) are read, and the file it leads to is read when that
# is a regular file outside the excluded folders; a link that leads to anything else, or
# nowhere, is unreadable. In a range, the paths git prints are read, from the
# repository's top down.
#
# In a range, the words git writes around the content are not read: the commit's hash,
# the diff header's words (its paths are read), index and mode lines and the
# no-newline marker. Every other line is. Not read in any mode: commit headers git does
# not print in this format (such as a merged tag's text), a message's text after a NUL
# byte, tags, and text in UTF-16 (names are matched as bytes).
#
# NAMES_DIR holds the lists the VM wrote for one run (mf.py write_names):
#   catalog.txt  every name the restored database defines
#   profile.txt  the segments of every path the profile requests
#   private.txt  the profile's private_names
#   allow.txt    the profile's leak_allow
#   manifest.txt each list's line count and sha256, as the VM computed them
# The copies must match the manifest, which must name each list once, or the check fails
# before scanning; a folder without a manifest fails too. This stops an incomplete or
# hand-made folder used by accident; it does not prove that a run wrote the folder.
#
# The rule. Text and names are compared after lower-casing and removing "_" and "-".
#   A private name is always checked and is found as a whole token (a run of letters,
#   digits, "_" and "-").
#   A catalog name or path segment is checked when it has at least 4 characters, is
#   not an ordinary word and is not on the allow list (compared the same way); it is
#   found anywhere, inside other letters too. A name is an ordinary word when it, as
#   written or compared, or a regular inflection of it, is in /usr/share/dict/words
#   or in generic-words.txt, the computing words that list lacks. The inflections
#   taken off are "s", "es", "ed", "ing", "er" and "est", with a final "e" put back,
#   "ies", "ied", "ier" and "iest" read as a "y", and a doubled last consonant read
#   once, each leaving a stem of 3 or more letters. A key named after an ordinary
#   word, that word followed by "id" or "ids", is ordinary too. Otherwise only the
#   whole name is looked up, so a compound of an ordinary word and other letters is
#   checked.
# --exclude skips files under DIR: the sample's own profile and application, which
# define the names they use. Nothing else is skipped; a file that cannot be read fails
# the check.
# Before scanning, a self-test plants a checked name inside other letters, in upper
# case, and a private name as a token, and must find each exactly once, and nothing
# in a line of English words.
#
# Prints counts only. Each hit goes to stderr as PLACE:line (PLACE:path for a hit in
# the path, PLACE:link for one in a link's text; range:line in a range) and the list
# and line of the name, never the name; an unreadable file goes there as "unreadable:
# PLACE". PLACE is the file's path on the machine, with every folder or file name in it
# that holds a checked name (a private name inside other letters too) replaced by
# [LIST#LINE] of that name; a masked path is followed by [inode N], so that
# `find FOLDER -inum N` finds the file. A place that still holds a checked name after
# that is printed as "[a place that holds a checked name] [inode N]". A path given with
# a trailing slash is read as without it. find's and git's own messages are never
# printed, in any mode: any of them, a warning from a command that succeeded too, fails
# the check with a fixed message that holds no path. Exits 1 on any hit, unreadable
# file or folder, such a message, list mismatch, failed self-test, or a range whose
# commits the scan did not all meet.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
EXCLUDES=()
while [[ ${1:-} == --exclude ]]; do
  d=$(cd "$2" 2>/dev/null && pwd -P) || { echo "leak check: a folder to exclude cannot be entered" >&2; exit 2; }
  EXCLUDES+=("$d"); shift 2
done
NAMES=${1:?usage: leak-check.sh [--exclude DIR]... NAMES_DIR files PATH...|tree|range BASE..TIP}
MODE=${2:?mode}
shift 2
DICT=/usr/share/dict/words
[[ -r $DICT ]] || { echo "leak check: no dictionary" >&2; exit 1; }
GENERIC=$HERE/generic-words.txt
grep -q '^[^#]' "$GENERIC" 2>/dev/null || { echo "leak check: no list of generic words" >&2; exit 1; }

for f in catalog profile private allow; do
  [[ -r $NAMES/$f.txt ]] || { echo "leak check: a names list is missing" >&2; exit 1; }
done
# The manifest names each of the four lists once, with the count and hash the copy
# must have.
if [[ ! -r $NAMES/manifest.txt ]]; then
  echo "names lists: no manifest"
  echo "leak check: use the names folder of a run (<run folder>/vm/names)" >&2; exit 1
fi
listed=$(awk '{ print $1 }' "$NAMES/manifest.txt" | LC_ALL=C sort | tr '\n' ' ')
if [[ $listed != "allow.txt catalog.txt private.txt profile.txt " ]]; then
  echo "names lists: not each of the lists is named exactly once in the manifest"; exit 1
fi
while read -r fname count sum; do
  have_count=$(grep -c '' "$NAMES/$fname" || true)
  have_sum=$(shasum -a 256 "$NAMES/$fname" | cut -c1-64)
  if [[ $have_count != "$count" || $have_sum != "$sum" ]]; then
    echo "names lists: the copies differ from the machine's manifest"; exit 1
  fi
done < "$NAMES/manifest.txt"
echo "names lists: match the machine's manifest"

work=$(mktemp -d "${TMPDIR:-/tmp}/mf-leak.XXXXXX")
trap 'rm -rf "$work"' EXIT
list=$work/files
# Each file goes on the list twice: its path as read, then its path on the machine.
# find's and git's own messages would print a path, so they go to files in $work,
# never to the terminal, and any of them fails the check, also when the command
# itself succeeded: a warning may stand for a file left unread.
listed() { { find "$1" \( -type f -o -type l \) -print0 2>>"$work/find-errors" || true; }; }
git_said() {
  echo "leak check: git reported an error or a warning (its text is not printed: it may hold a name)" >&2; exit 1
}
under() {  # PATH: a folder's files and links with their paths from the folder down; a file with its name
  local p=$1 f
  # A trailing slash reads as none: "link/" is the link itself, not the folder it leads to.
  while [[ $p == ?*/ ]]; do p=${p%/}; done
  if [[ -d $p && ! -L $p ]]; then
    listed "$p" | while IFS= read -r -d '' f; do printf '%s\0%s\0' "${f#"$p"/}" "$f"; done
  else
    printf '%s\0%s\0' "${p##*/}" "$p"
  fi
}
case $MODE in
  files)
    (($#)) || { echo "leak check: files needs paths" >&2; exit 2; }
    for p in "$@"; do under "$p"; done > "$list"
    ;;
  tree)
    # A failed listing is noted with its exit code, so it ends below with the fixed
    # message even if git wrote nothing.
    { { git -C "$HERE" ls-files -z --cached --others --exclude-standard -- . 2>>"$work/git-errors" \
          || echo "exit $?" >> "$work/git-errors"; } | while IFS= read -r -d '' f; do printf '%s\0%s\0' "$f" "$HERE/$f"; done
      [[ -d $HERE/results ]] && listed "$HERE/results" | while IFS= read -r -d '' f; do printf '%s\0%s\0' "${f#"$HERE"/}" "$f"; done
      for p in "$@"; do under "$p"; done
    } > "$list"
    ;;
  range)
    [[ ${1:-} == *..* ]] || { echo "leak check: range needs BASE..TIP" >&2; exit 2; }
    top=$(git -C "$HERE" rev-parse --show-toplevel 2>>"$work/git-errors") || git_said
    commits=$(git -C "$top" rev-list --count "$1" 2>>"$work/git-errors") || { echo "leak check: reading the range failed" >&2; exit 1; }
    [[ ! -s $work/git-errors ]] || git_said
    echo "commits read: $commits"
    # An empty range passes nothing: on main after a merge, BASE..HEAD with the default
    # base holds no commit.
    ((commits > 0)) || { echo "leak check: the range holds no commit; name the base (BASE..TIP)" >&2; exit 1; }
    # Each commit opens with a line of a NUL and its hash; then who made it and the
    # message, with no label words, up to a line holding only a NUL; then every diff as
    # text, with a rename shown as a deletion and an addition.
    git -C "$top" -c core.quotePath=false log -p --cc --text --no-textconv --no-renames --no-color --no-ext-diff \
      --no-mailmap --format='%x00%H%n%an <%ae>%n%cn <%ce>%n%B%n%x00' "$1" > "$work/range.txt" \
      2>>"$work/git-errors" || { echo "leak check: reading the range failed" >&2; exit 1; }
    printf 'range\0%s\0%s\0' "$top" "$commits" > "$list"
    ;;
  *) echo "leak check: unknown mode" >&2; exit 2 ;;
esac
if [[ -s $work/find-errors ]]; then
  echo "leak check: a folder could not be listed (its place is not printed: it may hold a name)" >&2; exit 1
fi
[[ ! -s $work/git-errors ]] || git_said

perl -e '
  use strict; use warnings;
  use Cwd qw(realpath);
  use File::Basename qw(dirname basename);
  my ($names, $dict, $generic, $list, $work, @excl) = @ARGV;
  sub norm { my $s = lc shift; $s =~ s/[_-]//g; return $s }
  my %dict;
  open my $d, "<", $dict or die; while (<$d>) { chomp; $dict{lc $_} = 1 } close $d;
  open my $g, "<", $generic or die; while (<$g>) { chomp; $dict{norm($_)} = 1 if length && !/^#/ } close $g;
  # A word and the stems a regular inflection leaves.
  my @inflections = ([qr/^(.+)s$/, ""], [qr/^(.+)es$/, ""], [qr/^(.+)ed$/, ""], [qr/^(.+)ed$/, "e"],
    [qr/^(.+)ing$/, ""], [qr/^(.+)ing$/, "e"], [qr/^(.+)er$/, ""], [qr/^(.+)er$/, "e"],
    [qr/^(.+)est$/, ""], [qr/^(.+)est$/, "e"], [qr/^(.+)ies$/, "y"], [qr/^(.+)ied$/, "y"],
    [qr/^(.+)ier$/, "y"], [qr/^(.+)iest$/, "y"], [qr/^(.+([b-df-hj-np-tv-z]))\2(?:ed|ing|er|est)$/, ""]);
  sub word {
    my $w = shift;
    return 1 if $dict{$w};
    for (@inflections) { my ($re, $add) = @$_; return 1 if $w =~ $re && length($1) >= 3 && $dict{"$1$add"} }
    return 0;
  }
  # A key named after an ordinary word ("<word>_id") tells no more than the word.
  sub ordinary { my $k = norm($_[0]); return word(lc $_[0]) || word($k) || ($k =~ /^(.{3,})ids?$/ && word($1)) }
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
      next if length($l) < 4 || ordinary($name) || $allow{norm($name)};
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
  # The place printed for a file: its path with each folder or file name in it that
  # holds a checked name masked, followed then by its inode. A private name is masked
  # inside other letters too, though only a whole token of it is a hit.
  my $all = join("|", map { quotemeta } sort { length($b) <=> length($a) } keys %{{ %sub, %tok }});
  my $re_all = length $all ? qr/($all)/ : undef;
  sub tag_of { my $n = norm($_[0]); return ($re_all && $n =~ $re_all) ? ($tok{$1} // $sub{$1}) : undef }
  sub place {
    my $p = shift;
    my $masked = 0;
    my $out = join "/", map { my $t = length($_) ? tag_of($_) : undef; defined $t ? do { $masked = 1; "[$t]" } : $_ }
      split m{/}, $p, -1;
    my $ino = (lstat $p)[1];
    my $at = defined $ino ? "[inode $ino]" : "";
    $out .= $at if $masked;
    return $out unless defined tag_of($out);
    my $none = "[a place that holds a checked name]";
    return defined tag_of("$none $at") ? $none : "$none $at";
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
  my ($scanned, $unreadable, $excluded, $miscount, @hits) = (0, 0, 0, 0);
  if (@paths && $paths[0] eq "range") {
    my ($top, $commits) = @paths[1, 2];
    my @rel = map { my $x = $_; (index($x, "$top/") == 0) ? substr($x, length($top) + 1) . "/" : () } @excl;
    # A path as git prints it, quoted when it holds a quote, a backslash or a control
    # character.
    sub unquote {
      my $s = shift;
      return $s unless $s =~ s/^"(.*)"$/$1/s;
      my %esc = (a => "\a", b => "\b", f => "\f", n => "\n", r => "\r", t => "\t", v => "\x0b", q{"} => q{"}, "\\" => "\\");
      $s =~ s{\\([0-7]{3}|.)}{length($1) == 3 ? chr(oct $1) : ($esc{$1} // $1)}ge;
      return $s;
    }
    sub excluded { my $p = shift; return scalar grep { index($p, $_) == 0 } @rel }
    open my $fh, "<", "$work/range.txt" or die;
    # $part: "message" (who made the commit and its message), "header" (the lines git
    # writes before a diff'"'"'s first hunk) or "hunk".
    my ($ln, $commit, $part, $file, $skip, $met, $gone, @blobs) = (0, "", "", "", 0, 0, 0);
    while (my $line = <$fh>) {
      $ln++;
      if ($line =~ /^\0([0-9a-f]{40})$/) { ($commit, $part, $file, $skip) = ($1, "message", "", 0); $met++; next }
      if ($part eq "message") {
        if ($line eq "\0\n") { $part = "" } else { scan_line($line, "range:$ln", \@hits) }
        next;
      }
      # A diff header: only the paths are read, not the words git writes around them.
      if ($line =~ /^diff --git (.+)$/) {
        my $rest = $1;
        my $l = length $rest;
        my $p = substr($rest, 2, ($l - 5) / 2);
        $file = ($l % 2 && $rest eq "a/$p b/$p") ? $p
          : ($rest =~ /^("(?:[^"\\]|\\.)*") "/) ? substr(unquote($1), 2) : $rest;
        ($part, $skip) = ("header", excluded($file));
        $scanned++;
        scan_line($rest, "range:$ln", \@hits) unless $skip;
        next;
      }
      if ($line =~ /^diff --(?:cc|combined) (.+)$/) {
        $file = unquote($1);
        ($part, $skip) = ("header", excluded($file));
        $scanned++;
        scan_line($file, "range:$ln", \@hits) unless $skip;
        next;
      }
      next if $skip;
      if ($part eq "header") {
        $part = "hunk" if $line =~ /^@@/;
        # git'"'"'s fixed lines: hashes, modes.
        next if $line =~ /^index [0-9a-f]+(?:,[0-9a-f]+)*\.\.[0-9a-f]+(?: [0-7]{6})?$/
          || $line =~ /^(?:(?:new|deleted) file mode|old mode|new mode|mode) [0-7]{6}(?:,[0-7]{6})*(?:\.\.[0-7]{6})?$/;
        # A merge'"'"'s combined diff of a file git takes for binary shows no content, even
        # with --text: the file as the merge left it is read whole below.
        if ($line eq "Binary files differ\n") { push @blobs, [$commit, $file, $ln]; next }
      } elsif ($line eq "\\ No newline at end of file\n") {
        next;
      }
      scan_line($line, "range:$ln", \@hits);
    }
    close $fh;
    # git ARGS read as a pipe, its stderr to the work file the shell checks after this
    # script: it may print a path.
    sub git_pipe {
      open my $save, ">&", \*STDERR or die;
      open STDERR, ">>", "$work/git-errors" or die;
      my $h; my $ok = open $h, "-|", "git", "-C", @_;
      open STDERR, ">&", $save or die;
      return $ok ? $h : undef;
    }
    for my $b (@blobs) {
      my ($c, $p, $at) = @$b;
      # The file in the merge'"'"'s tree. One the merge deletes leaves nothing to read; it
      # is counted and its place goes to stderr, so a lookup that failed is seen.
      my $th = git_pipe($top, "ls-tree", "-z", $c, "--", $p) or do { $unreadable++; next };
      my $entry = do { local $/; <$th> } // "";
      close $th or do { $unreadable++; next };
      my ($obj) = grep { defined } map { /^[0-7]{6} blob ([0-9a-f]+)\t(.*)$/s && $2 eq $p ? $1 : undef } split /\0/, $entry;
      unless (defined $obj) { $gone++; print STDERR "range:$at merge binary file not in the merge'"'"'s tree\n"; next }
      my $bh = git_pipe($top, "cat-file", "blob", $obj) or do { $unreadable++; next };
      my $n = 0;
      while (my $line = <$bh>) { $n++; scan_line($line, "range:$at merge file line $n", \@hits) }
      close $bh or $unreadable++;
      $scanned++;
    }
    printf "unreadable files: %d\n", $unreadable;
    printf "merge binary files not in the merge'"'"'s tree: %d\n", $gone;
    printf "commits scanned: %d\n", $met;
    if ($met != $commits) { $miscount = 1; print STDERR "leak check: the scan met $met commits of the $commits the range holds\n" }
  } else {
    # A path is read once for each place it is listed at (tree mode can list a file
    # under the same path twice); a file content once.
    my (%read_path, %read_link, %read_file, %counted);
    for (my $i = 0; $i < @paths; $i += 2) {
      my ($rel, $p) = @paths[$i, $i + 1];
      # Where the entry itself is, a link not followed; the exclusion goes by that.
      my $d = realpath(dirname($p));
      my $loc = defined $d ? ($d eq "/" ? "" : $d) . "/" . basename($p) : $p;
      if (grep { index($loc, "$_/") == 0 } @excl) { $excluded++ unless $counted{"x$loc"}++; next }
      next if $read_path{"$loc\0$rel"}++;
      my $at = place($p);
      scan_line($rel, "$at:path", \@hits);
      if (-l $p && !$read_link{$loc}++) {
        my $to = readlink $p;
        if (defined $to) { scan_line($to, "$at:link", \@hits) } else { $unreadable++; print STDERR "unreadable: $at\n" }
      }
      my $r = realpath($p);
      if (!defined $r || !-f $r || !-r $r) {
        unless ($counted{"u$loc"}++) { $unreadable++; print STDERR "unreadable: $at\n" }
        next;
      }
      next if grep { index($r, "$_/") == 0 } @excl;
      next if $read_file{$r}++;
      open my $fh, "<", $r or do { $unreadable++; print STDERR "unreadable: $at\n"; next };
      my $ln = 0;
      while (my $line = <$fh>) { $ln++; scan_line($line, "$at:$ln", \@hits) }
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
  exit((@hits || !$ok || $unreadable || $miscount) ? 1 : 0);
' "$NAMES" "$DICT" "$GENERIC" "$list" "$work" "${EXCLUDES[@]+"${EXCLUDES[@]}"}" || rc=$?
[[ ! -s $work/git-errors ]] || git_said
exit "${rc:-0}"
