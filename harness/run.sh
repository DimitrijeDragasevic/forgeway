#!/usr/bin/env bash
# Cumulative slice harness runner:
#   harness/run.sh <K> [--binary <PATH>] [--vm] [--red] [--record <OUT_FILE>]
#
# Compatible with Bash 3.2+ (macOS) and Bash 5+ (Linux).
set -euo pipefail

HARNESS_ROOT="$(cd -P "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -P "$HARNESS_ROOT/.." && pwd -P)"

# shellcheck source=harness/lib.sh
source "$HARNESS_ROOT/lib.sh"

usage() {
  cat >&2 <<'EOF'
usage: harness/run.sh <K> [--binary <PATH>] [--vm] [--red] [--record <OUT_FILE>]
EOF
}

die() {
  printf 'harness/run.sh: %s\n' "$*" >&2
  exit 1
}

K_ARG=""
BINARY_ARG=""
HARNESS_VM=0
HARNESS_RED=0
RECORD_OUT=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --binary)
      [ "$#" -ge 2 ] || { usage; exit 2; }
      BINARY_ARG="$2"
      shift 2
      ;;
    --binary=*)
      BINARY_ARG="${1#--binary=}"
      shift
      ;;
    --vm)
      HARNESS_VM=1
      shift
      ;;
    --red)
      HARNESS_RED=1
      shift
      ;;
    --record)
      [ "$#" -ge 2 ] || { usage; exit 2; }
      RECORD_OUT="$2"
      shift 2
      ;;
    --record=*)
      RECORD_OUT="${1#--record=}"
      shift
      ;;
    --*)
      printf 'harness/run.sh: unknown option: %s\n' "$1" >&2
      usage
      exit 2
      ;;
    *)
      if [ -n "$K_ARG" ]; then
        printf 'harness/run.sh: unexpected positional argument: %s\n' "$1" >&2
        usage
        exit 2
      fi
      K_ARG="$1"
      shift
      ;;
  esac
done

if [ -z "$K_ARG" ] || [[ ! "$K_ARG" =~ ^[0-9]+$ ]]; then
  printf 'harness/run.sh: <K> must be a non-negative integer\n' >&2
  usage
  exit 2
fi

K=$((K_ARG + 0))

if [ "$K" -eq 0 ]; then
  printf 'proven is 0; no stages to run\n'
  exit 0
fi

if [ "$K" -ge 2 ] && [ "$HARNESS_VM" -eq 0 ]; then
  printf 'harness/run.sh: stage %d requires --vm\n' "$K" >&2
  exit 2
fi

resolve_file_realpath() {
  local p="$1"
  local r=""
  if command -v realpath >/dev/null 2>&1; then
    if r="$(realpath "$p" 2>/dev/null)" && [ -n "$r" ]; then
      printf '%s\n' "$r"
      return 0
    fi
  fi
  if command -v readlink >/dev/null 2>&1; then
    if r="$(readlink -f "$p" 2>/dev/null)" && [ -n "$r" ]; then
      printf '%s\n' "$r"
      return 0
    fi
  fi
  if command -v perl >/dev/null 2>&1; then
    if r="$(perl -MCwd=abs_path -e 'my $r = abs_path($ARGV[0]); exit 1 unless defined $r; print "$r\n";' -- "$p" 2>/dev/null)" && [ -n "$r" ]; then
      printf '%s\n' "$r"
      return 0
    fi
  fi
  local dir base
  dir="$(cd -P "$(dirname "$p")" && pwd -P)"
  base="$(basename "$p")"
  printf '%s/%s\n' "$dir" "$base"
}

sha256_of_file() {
  local f="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$f" | awk '{ print tolower($1) }'
  elif [ -x /sbin/sha256sum ]; then
    /sbin/sha256sum "$f" | awk '{ print tolower($1) }'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$f" | awk '{ print tolower($1) }'
  else
    die "neither sha256sum nor shasum is installed"
  fi
}

# Verify stage files exist and parse `# CHECK: <ID> <new|baseline> — <description>` headers.
DECLARED_STAGE=()
DECLARED_ID=()
DECLARED_KIND=()

parse_stage_checks() {
  local stage_num="$1"
  local stage_file="$HARNESS_ROOT/stages/s${stage_num}.sh"
  [ -f "$stage_file" ] || die "missing stage script: $stage_file"

  local count_in_stage=0
  local new_in_stage=0
  local line lineno=0
  while IFS= read -r line || [ -n "$line" ]; do
    lineno=$((lineno + 1))
    if [[ "$line" =~ ^[[:space:]]*#[[:space:]]*CHECK:(.*)$ ]]; then
      local rest="${BASH_REMATCH[1]}"
      # Trim leading whitespace.
      rest="${rest#"${rest%%[![:space:]]*}"}"
      local cid="${rest%%[[:space:]]*}"
      local after_id="${rest#"$cid"}"
      after_id="${after_id#"${after_id%%[![:space:]]*}"}"
      local ckind="${after_id%%[[:space:]]*}"

      if [ -z "$cid" ] || { [ "$ckind" != "new" ] && [ "$ckind" != "baseline" ]; }; then
        die "malformed # CHECK header at s${stage_num}.sh:${lineno}: $line"
      fi

      local existing
      for existing in "${DECLARED_ID[@]:-}"; do
        [ -z "$existing" ] && continue
        if [ "$existing" = "$cid" ]; then
          die "duplicate check ID '$cid' declared in s${stage_num}.sh:${lineno}"
        fi
      done

      DECLARED_STAGE+=("$stage_num")
      DECLARED_ID+=("$cid")
      DECLARED_KIND+=("$ckind")
      count_in_stage=$((count_in_stage + 1))
      if [ "$ckind" = "new" ]; then
        new_in_stage=$((new_in_stage + 1))
      fi
    fi
  done < "$stage_file"

  if [ "$count_in_stage" -eq 0 ]; then
    die "stage s${stage_num}.sh declares zero '# CHECK:' entries"
  fi
  if [ "$HARNESS_RED" -eq 1 ] && [ "$stage_num" -eq "$K" ] && [ "$new_in_stage" -eq 0 ]; then
    die "stage s${stage_num}.sh declares zero 'new' checks for --red"
  fi
}

stage_idx=1
while [ "$stage_idx" -le "$K" ]; do
  parse_stage_checks "$stage_idx"
  stage_idx=$((stage_idx + 1))
done

# Resolve --binary and enforce clean-tree provenance.
if [ -z "$BINARY_ARG" ]; then
  BINARY_ARG="$REPO_ROOT/target/release/forgeway"
fi
[ -f "$BINARY_ARG" ] || die "binary does not exist: $BINARY_ARG"
[ -x "$BINARY_ARG" ] || die "binary is not executable: $BINARY_ARG"

FORGEWAY_REAL="$(resolve_file_realpath "$BINARY_ARG")"
FORGEWAY_BIN="$FORGEWAY_REAL"
BINARY_SHA256="$(sha256_of_file "$FORGEWAY_REAL")"

verify_clean_worktree_for_binary() {
  local tree_arg="$1"
  local label="$2"
  [ -d "$tree_arg" ] || die "${label} does not exist: $tree_arg"
  local top_dir=""
  top_dir="$(git -C "$tree_arg" rev-parse --show-toplevel 2>/dev/null)" || \
    die "${label} is not a git worktree: $tree_arg"
  local inside_wt=""
  inside_wt="$(git -C "$tree_arg" rev-parse --is-inside-work-tree 2>/dev/null || true)"
  if [ "$inside_wt" != "true" ] || [ -z "$top_dir" ]; then
    die "${label} is not a git worktree: $tree_arg"
  fi
  local wt_status=""
  wt_status="$(git -C "$top_dir" status --porcelain --untracked-files=normal)"
  if [ -n "$wt_status" ]; then
    die "refusing binary from dirty ${label}: $top_dir"
  fi
  printf '%s\n' "$top_dir"
}

BINARY_REPO_ROOT=""
BINARY_COMMIT=""
bin_dir="$(dirname "$FORGEWAY_REAL")"
if BINARY_REPO_ROOT="$(git -C "$bin_dir" rev-parse --show-toplevel 2>/dev/null)" && \
   [ "$(git -C "$bin_dir" rev-parse --is-inside-work-tree 2>/dev/null || true)" = "true" ]; then
  bin_status="$(git -C "$BINARY_REPO_ROOT" status --porcelain --untracked-files=normal)"
  if [ -n "$bin_status" ]; then
    die "refusing binary from dirty git worktree: $BINARY_REPO_ROOT"
  fi
  BINARY_COMMIT="$(git -C "$BINARY_REPO_ROOT" rev-parse HEAD)"
  if [ -n "${FORGEWAY_BINARY_TREE:-}" ]; then
    explicit_tree_root="$(verify_clean_worktree_for_binary "$FORGEWAY_BINARY_TREE" "FORGEWAY_BINARY_TREE")"
    explicit_tree_head="$(git -C "$explicit_tree_root" rev-parse HEAD)"
    if [ "$explicit_tree_head" != "$BINARY_COMMIT" ]; then
      die "FORGEWAY_BINARY_TREE HEAD ($explicit_tree_head) does not match binary worktree HEAD ($BINARY_COMMIT)"
    fi
  fi
  if [ -n "${FORGEWAY_BINARY_COMMIT:-}" ]; then
    if [[ ! "$FORGEWAY_BINARY_COMMIT" =~ ^[0-9a-fA-F]{7,40}$ ]]; then
      die "FORGEWAY_BINARY_COMMIT must be a clean git commit hash (got '$FORGEWAY_BINARY_COMMIT')"
    fi
    resolved_override="$(git -C "$BINARY_REPO_ROOT" rev-parse --verify "${FORGEWAY_BINARY_COMMIT}^{commit}" 2>/dev/null)" || \
      die "FORGEWAY_BINARY_COMMIT ($FORGEWAY_BINARY_COMMIT) not found in binary worktree ($BINARY_REPO_ROOT)"
    if [ "$resolved_override" != "$BINARY_COMMIT" ]; then
      die "FORGEWAY_BINARY_COMMIT ($FORGEWAY_BINARY_COMMIT) does not match binary worktree HEAD ($BINARY_COMMIT)"
    fi
  fi
else
  if [ -z "${FORGEWAY_BINARY_TREE:-}" ]; then
    die "binary is outside a git worktree and FORGEWAY_BINARY_TREE is not set"
  fi
  BINARY_REPO_ROOT="$(verify_clean_worktree_for_binary "$FORGEWAY_BINARY_TREE" "FORGEWAY_BINARY_TREE")"
  BINARY_COMMIT="$(git -C "$BINARY_REPO_ROOT" rev-parse HEAD 2>/dev/null)" || \
    die "failed to resolve HEAD in FORGEWAY_BINARY_TREE: $BINARY_REPO_ROOT"
  if [ -n "${FORGEWAY_BINARY_COMMIT:-}" ]; then
    if [[ ! "$FORGEWAY_BINARY_COMMIT" =~ ^[0-9a-fA-F]{7,40}$ ]]; then
      die "FORGEWAY_BINARY_COMMIT must be a clean git commit hash (got '$FORGEWAY_BINARY_COMMIT')"
    fi
    resolved_override="$(git -C "$BINARY_REPO_ROOT" rev-parse --verify "${FORGEWAY_BINARY_COMMIT}^{commit}" 2>/dev/null)" || \
      die "FORGEWAY_BINARY_COMMIT ($FORGEWAY_BINARY_COMMIT) not found in FORGEWAY_BINARY_TREE ($BINARY_REPO_ROOT)"
    if [ "$resolved_override" != "$BINARY_COMMIT" ]; then
      die "FORGEWAY_BINARY_COMMIT ($FORGEWAY_BINARY_COMMIT) does not match FORGEWAY_BINARY_TREE HEAD ($BINARY_COMMIT)"
    fi
  fi
fi

# Resolve harness repository commit (refuse dirty harness tree when writing --record).
HARNESS_COMMIT=""
if harness_head="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null)"; then
  harness_status="$(git -C "$REPO_ROOT" status --porcelain --untracked-files=normal)"
  if [ -n "$harness_status" ]; then
    if [ -n "$RECORD_OUT" ]; then
      die "refusing to write --record from a dirty harness git worktree"
    fi
    HARNESS_COMMIT="${harness_head}-dirty"
  else
    HARNESS_COMMIT="$harness_head"
  fi
else
  if [ -n "$RECORD_OUT" ]; then
    die "refusing to write --record outside a git repository"
  fi
  HARNESS_COMMIT="uncommitted"
fi

# Resolve pinned engines (OpenTofu + Terraform).
if [ -z "${FORGEWAY_TEST_TOFU:-}" ] || [ ! -x "${FORGEWAY_TEST_TOFU:-}" ] || \
   [ -z "${FORGEWAY_TEST_TERRAFORM:-}" ] || [ ! -x "${FORGEWAY_TEST_TERRAFORM:-}" ]; then
  [ -f "$REPO_ROOT/scripts/fetch-engines.sh" ] || die "missing engine fetcher: $REPO_ROOT/scripts/fetch-engines.sh"
  fetch_out="$(bash "$REPO_ROOT/scripts/fetch-engines.sh")"
  while IFS= read -r fline || [ -n "$fline" ]; do
    fline="${fline#export }"
    case "$fline" in
      FORGEWAY_TEST_TOFU=*)
        val="${fline#FORGEWAY_TEST_TOFU=}"
        val="${val%\"}"; val="${val#\"}"
        val="${val%\'}"; val="${val#\'}"
        val="${val//\'\\\'\'/\'}"
        FORGEWAY_TEST_TOFU="$val"
        ;;
      FORGEWAY_TEST_TERRAFORM=*)
        val="${fline#FORGEWAY_TEST_TERRAFORM=}"
        val="${val%\"}"; val="${val#\"}"
        val="${val%\'}"; val="${val#\'}"
        val="${val//\'\\\'\'/\'}"
        FORGEWAY_TEST_TERRAFORM="$val"
        ;;
    esac
  done <<<"$fetch_out"
fi

[ -n "${FORGEWAY_TEST_TOFU:-}" ] && [ -f "$FORGEWAY_TEST_TOFU" ] && [ -x "$FORGEWAY_TEST_TOFU" ] || \
  die "FORGEWAY_TEST_TOFU is missing or not executable: ${FORGEWAY_TEST_TOFU:-<unset>}"
[ -n "${FORGEWAY_TEST_TERRAFORM:-}" ] && [ -f "$FORGEWAY_TEST_TERRAFORM" ] && [ -x "$FORGEWAY_TEST_TERRAFORM" ] || \
  die "FORGEWAY_TEST_TERRAFORM is missing or not executable: ${FORGEWAY_TEST_TERRAFORM:-<unset>}"

TOFU_REAL="$(resolve_file_realpath "$FORGEWAY_TEST_TOFU")"
TERRAFORM_REAL="$(resolve_file_realpath "$FORGEWAY_TEST_TERRAFORM")"

# Validate sample fixture inputs before creating scratch directory.
SAMPLE_REPO_SRC="$REPO_ROOT/harness/fixtures/sample-repo"
SAMPLE_APP_SRC="$REPO_ROOT/measurements/real-app/sample/app"
[ -d "$SAMPLE_REPO_SRC" ] || die "missing sample repository fixture directory: $SAMPLE_REPO_SRC"
[ -d "$SAMPLE_APP_SRC" ] || die "missing sample app directory: $SAMPLE_APP_SRC"

CALLER_HOME="${HOME:-}"
CALLER_TMPDIR="${TMPDIR:-/tmp}"
CALLER_USER="${USER:-${LOGNAME:-}}"
CALLER_HOST="$(hostname 2>/dev/null || true)"
CALLER_PATH="${PATH:-/usr/bin:/bin}"

WORK="$(mktemp -d "${CALLER_TMPDIR%/}/forgeway-harness.XXXXXX")"
RUNNER_PID=""

kill_runner_session() {
  local sig="${1:-TERM}"
  if [ -z "$RUNNER_PID" ] || [[ ! "$RUNNER_PID" =~ ^[0-9]+$ ]]; then
    return 0
  fi
  local self_pid="$$"
  kill "-$sig" "-$RUNNER_PID" 2>/dev/null || true
  kill "-$sig" "$RUNNER_PID" 2>/dev/null || true

  local rsess=""
  if [ -n "$WORK" ] && [ -f "$WORK/.runner_sess" ]; then
    rsess="$(tr -d '[:space:]' < "$WORK/.runner_sess" 2>/dev/null || true)"
  fi

  local ps_out=""
  if ps_out="$(PATH="$CALLER_PATH:/usr/bin:/bin:/usr/sbin:/sbin" LC_ALL=C ps -A -o pid= -o ppid= -o pgid= -o sess= 2>/dev/null)" && [[ "$ps_out" == *[![:space:]]* ]]; then
    :
  elif ps_out="$(PATH="$CALLER_PATH:/usr/bin:/bin:/usr/sbin:/sbin" LC_ALL=C ps -A -o pid= -o ppid= -o pgid= -o sid= 2>/dev/null)" && [[ "$ps_out" == *[![:space:]]* ]]; then
    :
  else
    ps_out=""
  fi

  if [ -n "$ps_out" ]; then
    local targets=""
    targets="$(
      printf '%s\n' "$ps_out" | awk -v rpid="$RUNNER_PID" -v rsess="$rsess" -v spid="$self_pid" '
        {
          pid = $1 + 0
          ppid = $2 + 0
          pgid = $3 + 0
          st = $4
          parent[pid] = ppid
          pgrp[pid] = pgid
          sess[pid] = st
          pids[++n] = pid
        }
        END {
          cur = spid + 0
          guard = 0
          while (cur > 0 && guard < 64) {
            anc[cur] = 1
            if (!(cur in parent) || parent[cur] == cur) break
            cur = parent[cur]
            guard++
          }
          ssess = ((spid + 0) in sess) ? sess[spid + 0] : ""
          rnum = rpid + 0
          tsess = rsess
          if (tsess == "" && (rnum in sess)) tsess = sess[rnum]
          for (i = 1; i <= n; i++) {
            p = pids[i]
            if (p in anc) continue
            if (parent[p] == (spid + 0)) continue
            hit = 0
            if (tsess != "" && tsess != ssess && tsess != "0" && sess[p] == tsess) hit = 1
            if (sess[p] ~ /^[0-9]+$/ && (sess[p] + 0) == rnum && sess[p] != ssess && rnum != (spid + 0)) hit = 1
            if (hit) printf "%d %d\n", p, pgrp[p]
          }
        }
      '
    )"
    if [ -n "$targets" ]; then
      local tp tpg
      while read -r tp tpg; do
        [ -z "${tp:-}" ] && continue
        if [ -n "${tpg:-}" ] && [ "$tpg" -gt 1 ]; then
          kill "-$sig" "-$tpg" 2>/dev/null || true
        fi
        kill "-$sig" "$tp" 2>/dev/null || true
      done <<<"$targets"
    fi
  fi

  if [ "$(uname -s 2>/dev/null || true)" = "Darwin" ] && command -v perl >/dev/null 2>&1; then
    perl -e '
      my ($sig, $target, $spid) = @ARGV;
      $target += 0;
      $spid += 0;
      my $ssid = syscall(310, 0);
      exit 0 if $ssid <= 0 || $ssid == $target;
      for (my $p = 2; $p <= 99999; $p++) {
        next if $p == $$ || $p == $spid;
        next unless kill(0, $p);
        if (syscall(310, $p) == $target) {
          kill $sig, $p;
        }
      }
    ' "$sig" "$RUNNER_PID" "$self_pid" 2>/dev/null || true
  fi
}

cleanup_work() {
  kill_runner_session TERM
  kill_runner_session KILL
  if [ "${HARNESS_KEEP_WORK:-0}" != "1" ] && [ -n "$WORK" ] && [ -d "$WORK" ]; then
    rm -rf "$WORK"
  fi
}
trap cleanup_work EXIT

mkdir -p \
  "$WORK/home" \
  "$WORK/tmp" \
  "$WORK/bins/both" \
  "$WORK/bins/tofu-only" \
  "$WORK/bins/terraform-only" \
  "$WORK/bins/sys" \
  "$WORK/repo/app"
chmod 700 "$WORK/home" "$WORK/tmp"

ln -s "$TOFU_REAL" "$WORK/bins/both/tofu"
ln -s "$TERRAFORM_REAL" "$WORK/bins/both/terraform"
ln -s "$TOFU_REAL" "$WORK/bins/tofu-only/tofu"
ln -s "$TERRAFORM_REAL" "$WORK/bins/terraform-only/terraform"
ln -sf "$FORGEWAY_BIN" "$WORK/bins/sys/forgeway"

SYS_UTILS=(
  sh bash env git cp mv rm mkdir cat grep sed awk tr cut head tail wc sort uniq
  find ls chmod ln dirname basename pwd uname mktemp touch date sleep kill ps
  mount shasum sha256sum true false test printf seq diff cmp xargs tee id
  hostname perl readlink realpath stat sysctl vm_stat df
)
if [ "$HARNESS_VM" -eq 1 ]; then
  SYS_UTILS+=(limactl ssh tar gzip curl python3 jq)
  if [ "$(uname -s)" = "Linux" ]; then
    SYS_UTILS+=(bwrap sudo ip nft node npm)
  fi
fi
for util in "${SYS_UTILS[@]}"; do
  if util_path="$(PATH="$CALLER_PATH:/usr/bin:/bin:/usr/sbin:/sbin" type -P "$util" 2>/dev/null)"; then
    if [ -n "$util_path" ] && [ -x "$util_path" ] && [ ! -e "$WORK/bins/sys/$util" ]; then
      ln -s "$util_path" "$WORK/bins/sys/$util"
    fi
  fi
done

# Populate $WORK/repo from fixtures + sample app and initialize a clean local git repo (no origin).
cp -Rp "$SAMPLE_REPO_SRC/." "$WORK/repo/"
cp -Rp "$SAMPLE_APP_SRC/." "$WORK/repo/app/"

env -i \
  HOME="$WORK/home" \
  TMPDIR="$WORK/tmp" \
  LANG="C.UTF-8" \
  LC_ALL="C.UTF-8" \
  GIT_CONFIG_NOSYSTEM="1" \
  PATH="$WORK/bins/sys" \
  bash -c '
    set -euo pipefail
    repo="$1"
    if ! git init -q -b main "$repo" 2>/dev/null; then
      git init -q "$repo"
      git -C "$repo" symbolic-ref HEAD refs/heads/main
    fi
    git -C "$repo" config user.name "Harness"
    git -C "$repo" config user.email "harness@example.invalid"
    git -C "$repo" config commit.gpgsign false
    git -C "$repo" add -A
    git -C "$repo" commit -q -m "initial" --allow-empty
  ' _ "$WORK/repo"

# Collect clean tool version lines and OS/arch for the run record.
OS_NAME="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH_NAME="$(uname -m)"
OS_ARCH="${OS_NAME}/${ARCH_NAME}"

GIT_VER="$(
  env -i HOME="$WORK/home" TMPDIR="$WORK/tmp" LANG="C.UTF-8" LC_ALL="C.UTF-8" PATH="$WORK/bins/sys" \
    git --version 2>/dev/null | head -n 1
)"
TOFU_VER="$(
  env -i HOME="$WORK/home" TMPDIR="$WORK/tmp" LANG="C.UTF-8" LC_ALL="C.UTF-8" PATH="$WORK/bins/both:$WORK/bins/sys" \
    "$TOFU_REAL" version 2>/dev/null | head -n 1
)"
TERRAFORM_VER="$(
  env -i HOME="$WORK/home" TMPDIR="$WORK/tmp" LANG="C.UTF-8" LC_ALL="C.UTF-8" CHECKPOINT_DISABLE="1" PATH="$WORK/bins/both:$WORK/bins/sys" \
    "$TERRAFORM_REAL" version 2>/dev/null | head -n 1
)"

RESULTS_FILE="$WORK/results.tsv"
STAGE_LOG="$WORK/stage-output.log"
: > "$RESULTS_FILE"
: > "$STAGE_LOG"

STAGE_RUNNER_SCRIPT="$WORK/run-stages.sh"
cat > "$STAGE_RUNNER_SCRIPT" <<'EOF'
#!/usr/bin/env bash
set -uo pipefail
if _rs="$(LC_ALL=C ps -o sess= -p "$$" 2>/dev/null)" && [ -n "${_rs//[[:space:]]/}" ]; then
  printf '%s\n' "${_rs//[[:space:]]/}" > "$WORK/.runner_sess"
elif _rs="$(LC_ALL=C ps -o sid= -p "$$" 2>/dev/null)" && [ -n "${_rs//[[:space:]]/}" ]; then
  printf '%s\n' "${_rs//[[:space:]]/}" > "$WORK/.runner_sess"
fi
k="$1"
s=1
while [ "$s" -le "$k" ]; do
  cd "$WORK/repo" || exit 1
  bash "$HARNESS_ROOT/stages/s${s}.sh"
  rc=$?
  if [ "$rc" -ne 0 ]; then
    exit "$rc"
  fi
  s=$((s + 1))
done
exit 0
EOF
chmod +x "$STAGE_RUNNER_SCRIPT"

ENV_ARGS=(
  HOME="$WORK/home"
  TMPDIR="$WORK/tmp"
  LANG="C.UTF-8"
  LC_ALL="C.UTF-8"
  PATH="$WORK/bins/both:$WORK/bins/sys"
  WORK="$WORK"
  HARNESS_ROOT="$HARNESS_ROOT"
  FORGEWAY_BIN="$FORGEWAY_REAL"
  TOFU_BIN="$TOFU_REAL"
  TERRAFORM_BIN="$TERRAFORM_REAL"
  ENGINE_BOTH_DIR="$WORK/bins/both"
  TOFU_ONLY_DIR="$WORK/bins/tofu-only"
  TERRAFORM_ONLY_DIR="$WORK/bins/terraform-only"
  SYS_BIN_DIR="$WORK/bins/sys"
  HARNESS_RED="$HARNESS_RED"
  HARNESS_VM="$HARNESS_VM"
  HARNESS_RESULTS_FILE="$RESULTS_FILE"
)
if [ "$HARNESS_VM" -eq 1 ]; then
  DEFAULT_CHROME_BIN=""
  if [ -x "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" ]; then
    DEFAULT_CHROME_BIN="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
  fi
  DEFAULT_LIMA_VM="fw-slice-2-t1"
  if [ -z "${HARNESS_LIMA_VM:-}" ] && command -v limactl >/dev/null 2>&1; then
    if ! HOME="$CALLER_HOME" limactl list --format '{{.Name}}' 2>/dev/null | grep -qx "$DEFAULT_LIMA_VM" && \
       HOME="$CALLER_HOME" limactl list --format '{{.Name}}' 2>/dev/null | grep -qx "mf-slice-2-t1"; then
      DEFAULT_LIMA_VM="mf-slice-2-t1"
    fi
  fi
  ENV_ARGS+=(
    HARNESS_LIMA_HOME="$CALLER_HOME"
    HARNESS_LIMA_VM="${HARNESS_LIMA_VM:-$DEFAULT_LIMA_VM}"
    HARNESS_BINARY_COMMIT="$BINARY_COMMIT"
    HARNESS_BINARY_REPO_ROOT="$BINARY_REPO_ROOT"
    FORGEWAY_LINUX_BIN="${FORGEWAY_LINUX_BIN:-}"
    HARNESS_CHROME_BIN="${HARNESS_CHROME_BIN:-$DEFAULT_CHROME_BIN}"
  )
fi

STAGE_EXIT_RC=0
set +m
if command -v setsid >/dev/null 2>&1; then
  setsid env -i "${ENV_ARGS[@]}" "$WORK/bins/sys/bash" "$STAGE_RUNNER_SCRIPT" "$K" >"$STAGE_LOG" 2>&1 &
  RUNNER_PID=$!
elif command -v perl >/dev/null 2>&1; then
  perl -MPOSIX=setsid -e 'POSIX::setsid() != -1 or die $!; exec @ARGV' -- \
    env -i "${ENV_ARGS[@]}" "$WORK/bins/sys/bash" "$STAGE_RUNNER_SCRIPT" "$K" >"$STAGE_LOG" 2>&1 &
  RUNNER_PID=$!
else
  (
    set -m
    env -i "${ENV_ARGS[@]}" "$WORK/bins/sys/bash" "$STAGE_RUNNER_SCRIPT" "$K" >"$STAGE_LOG" 2>&1
  ) &
  RUNNER_PID=$!
fi

wait "$RUNNER_PID" || STAGE_EXIT_RC=$?

# If a stage booted a stopped Lima VM during this harness run, stop it cleanly before leftovers check.
if [ -f "$WORK/.lima-started-by-harness" ]; then
  _started_vm="$(tr -d '[:space:]' < "$WORK/.lima-started-by-harness" 2>/dev/null || true)"
  if [ -n "$_started_vm" ]; then
    HOME="$CALLER_HOME" PATH="$CALLER_PATH:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
      limactl stop "$_started_vm" >/dev/null 2>&1 || true
  fi
fi

# Run Rule 8 leftovers check before cleaning up $RUNNER_PID's session and process group.
LEFTOVERS_RC=0
LEFTOVERS_DIAG=""
PATH="$CALLER_PATH:/usr/bin:/bin:/usr/sbin:/sbin" \
  LEFTOVERS_DIAG="$(check_no_leftovers "$WORK" "$WORK/tmp" "$RUNNER_PID")" || LEFTOVERS_RC=$?

# Clean up any leaked session or process group immediately after recording leftovers outcome.
kill_runner_session TERM
kill_runner_session KILL

# Evaluate check results against declared `# CHECK:` headers across stages 1..K.
OVERALL_OK=1
FAILURE_NOTES=()

if [ "$STAGE_EXIT_RC" -ne 0 ]; then
  OVERALL_OK=0
  FAILURE_NOTES+=("stage runner exited with status ${STAGE_EXIT_RC}")
fi

# Check for malformed, duplicate, or undeclared check IDs in $RESULTS_FILE.
declare_list_file="$WORK/declared-ids.txt"
: > "$declare_list_file"
idx=0
while [ "$idx" -lt "${#DECLARED_ID[@]}" ]; do
  printf '%s\t%s\t%s\n' "${DECLARED_ID[$idx]}" "${DECLARED_STAGE[$idx]}" "${DECLARED_KIND[$idx]}" >> "$declare_list_file"
  idx=$((idx + 1))
done

while IFS= read -r rline || [ -n "$rline" ]; do
  [ -z "$rline" ] && continue
  rid="${rline%%$'\t'*}"
  rest="${rline#*$'\t'}"
  routcome="${rest%%$'\t'*}"
  if [ "$routcome" != "PASS" ] && [ "$routcome" != "FAIL" ]; then
    OVERALL_OK=0
    FAILURE_NOTES+=("invalid outcome '${routcome}' recorded for check '${rid}'")
  fi
  if ! awk -F'\t' -v id="$rid" '$1 == id { found=1 } END { exit(found ? 0 : 1) }' "$declare_list_file"; then
    OVERALL_OK=0
    FAILURE_NOTES+=("undeclared check ID '${rid}' recorded in results")
  fi
done < "$RESULTS_FILE"

CHECK_REPORT_PREFIXES=()
CHECK_REPORT_MSGS=()
CHECK_REPORT_IS_FIXED=()
idx=0
while [ "$idx" -lt "${#DECLARED_ID[@]}" ]; do
  cid="${DECLARED_ID[$idx]}"
  cstage="${DECLARED_STAGE[$idx]}"
  ckind="${DECLARED_KIND[$idx]}"

  matches="$(awk -F'\t' -v id="$cid" '$1 == id { print }' "$RESULTS_FILE")"
  if [ -z "$matches" ]; then
    OVERALL_OK=0
    FAILURE_NOTES+=("check '${cid}' (stage ${cstage}, ${ckind}) reported no result")
    CHECK_REPORT_PREFIXES+=("check ${cid} [stage=${cstage} kind=${ckind}] MISSING — ")
    CHECK_REPORT_MSGS+=("no result reported")
    CHECK_REPORT_IS_FIXED+=("1")
  else
    mcount="$(printf '%s\n' "$matches" | wc -l | tr -d ' ')"
    first_line="${matches%%$'\n'*}"
    rest="${first_line#*$'\t'}"
    coutcome="${rest%%$'\t'*}"
    cmsg="$(_harness_sanitize_field "${rest#*$'\t'}")"

    if [ "$mcount" -gt 1 ]; then
      OVERALL_OK=0
      FAILURE_NOTES+=("check '${cid}' reported ${mcount} times (expected once)")
    fi

    CHECK_REPORT_PREFIXES+=("check ${cid} [stage=${cstage} kind=${ckind}] ${coutcome} — ")
    CHECK_REPORT_MSGS+=("$cmsg")
    CHECK_REPORT_IS_FIXED+=("0")

    if [ "$HARNESS_RED" -eq 0 ]; then
      if [ "$coutcome" != "PASS" ]; then
        OVERALL_OK=0
        FAILURE_NOTES+=("check '${cid}' reported ${coutcome}")
      fi
    else
      if [ "$cstage" -lt "$K" ]; then
        if [ "$coutcome" != "PASS" ]; then
          OVERALL_OK=0
          FAILURE_NOTES+=("earlier stage ${cstage} check '${cid}' must PASS in --red mode (got ${coutcome})")
        fi
      else
        if [ "$ckind" = "baseline" ] && [ "$coutcome" != "PASS" ]; then
          OVERALL_OK=0
          FAILURE_NOTES+=("stage ${cstage} baseline check '${cid}' must PASS in --red mode (got ${coutcome})")
        elif [ "$ckind" = "new" ] && [ "$coutcome" != "FAIL" ]; then
          OVERALL_OK=0
          FAILURE_NOTES+=("stage ${cstage} new check '${cid}' must FAIL on baseline in --red mode (got ${coutcome})")
        fi
      fi
    fi
  fi
  idx=$((idx + 1))
done

if [ "$LEFTOVERS_RC" -ne 0 ]; then
  OVERALL_OK=0
  FAILURE_NOTES+=("leftovers check failed")
fi

MODE_LABEL="normal"
if [ "$HARNESS_RED" -eq 1 ]; then
  MODE_LABEL="red"
fi

VERDICT_LABEL="PASS"
if [ "$OVERALL_OK" -eq 0 ]; then
  VERDICT_LABEL="FAIL"
fi

scrub_free_text() {
  local work_val="$WORK"
  local repo_val="$REPO_ROOT"
  WORK="$work_val" \
  HARNESS_CALLER_WORK="$work_val" \
  TMPDIR="$work_val/tmp" \
  HARNESS_CALLER_TMPDIR="$CALLER_TMPDIR" \
  HOME="$work_val/home" \
  HARNESS_CALLER_HOME="$CALLER_HOME" \
  USER="$CALLER_USER" \
  HARNESS_CALLER_USER="$CALLER_USER" \
  HARNESS_CALLER_HOST="$CALLER_HOST" \
  HARNESS_ROOT="$HARNESS_ROOT" \
  REPO_ROOT="$repo_val" \
  HARNESS_REPO_ROOT="$repo_val" \
  HARNESS_BINARY_REPO_ROOT="$BINARY_REPO_ROOT" \
  FORGEWAY_BIN="$FORGEWAY_REAL" \
  TOFU_BIN="$TOFU_REAL" \
  TERRAFORM_BIN="$TERRAFORM_REAL" \
  scrub_record_text "$1"
}

# Scrub only free-text check message payloads, never structured prefixes or headers.
SCRUBBED_CHECK_MSGS=()
if [ "${#CHECK_REPORT_MSGS[@]}" -gt 0 ]; then
  msg_batch=""
  idx=0
  while [ "$idx" -lt "${#CHECK_REPORT_MSGS[@]}" ]; do
    msg_batch+="${CHECK_REPORT_MSGS[$idx]}"$'\n'
    idx=$((idx + 1))
  done
  msg_batch+="."
  scrubbed_batch="$(scrub_free_text "$msg_batch")"
  while IFS= read -r sline; do
    SCRUBBED_CHECK_MSGS+=("$sline")
  done <<<"$scrubbed_batch"
fi

CLEAN_RECORD="harness_commit: ${HARNESS_COMMIT}
binary_commit: ${BINARY_COMMIT}
binary_sha256: ${BINARY_SHA256}
os_arch: ${OS_ARCH}
mode: ${MODE_LABEL}
vm: ${HARNESS_VM}
stages: 1..${K}
tool_git: ${GIT_VER}
tool_tofu: ${TOFU_VER}
tool_terraform: ${TERRAFORM_VER}"

idx=0
while [ "$idx" -lt "${#CHECK_REPORT_PREFIXES[@]}" ]; do
  if [ "${CHECK_REPORT_IS_FIXED[$idx]}" = "1" ]; then
    CLEAN_RECORD+=$'\n'"${CHECK_REPORT_PREFIXES[$idx]}${CHECK_REPORT_MSGS[$idx]}"
  else
    CLEAN_RECORD+=$'\n'"${CHECK_REPORT_PREFIXES[$idx]}${SCRUBBED_CHECK_MSGS[$idx]:-}"
  fi
  idx=$((idx + 1))
done

if [ "$LEFTOVERS_RC" -eq 0 ]; then
  CLEAN_RECORD+=$'\n'"leftovers: PASS"
else
  clean_leftovers="$(_harness_sanitize_field "$LEFTOVERS_DIAG")"
  scrubbed_leftovers="$(_harness_sanitize_field "$(scrub_free_text "$clean_leftovers")")"
  CLEAN_RECORD+=$'\n'"leftovers: FAIL — ${scrubbed_leftovers}"
fi

if [ "${#FAILURE_NOTES[@]}" -gt 0 ]; then
  for fnote in "${FAILURE_NOTES[@]}"; do
    clean_fnote="$(_harness_sanitize_field "$fnote")"
    scrubbed_fnote="$(_harness_sanitize_field "$(scrub_free_text "$clean_fnote")")"
    CLEAN_RECORD+=$'\n'"reason: ${scrubbed_fnote}"
  done
fi

CLEAN_RECORD+=$'\n'"verdict: ${VERDICT_LABEL}"

if { [ "$STAGE_EXIT_RC" -ne 0 ] || [ "$OVERALL_OK" -eq 0 ]; } && [ -s "$STAGE_LOG" ]; then
  scrubbed_stage_log="$(scrub_free_text "$(cat "$STAGE_LOG")")"
  printf '%s\n' "$scrubbed_stage_log" >&2
fi

printf '%s\n' "$CLEAN_RECORD"

if [ -n "$RECORD_OUT" ]; then
  mkdir -p "$(dirname "$RECORD_OUT")"
  printf '%s\n' "$CLEAN_RECORD" > "$RECORD_OUT"
fi

if [ "$OVERALL_OK" -eq 1 ]; then
  exit 0
else
  exit 1
fi
