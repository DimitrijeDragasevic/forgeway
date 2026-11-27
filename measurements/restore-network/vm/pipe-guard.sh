#!/usr/bin/env bash
# Static guard against a pipeline that ends in a reader that stops early (grep
# -q and -m, head, sed q, awk exit, read): under pipefail the writer can die of
# SIGPIPE after the match and the pipeline then fails although the match was
# found. The detector, its bad and safe forms, and the scan of the slice's
# tracked .sh files are in pipe_guard.py; this runs it.
exec python3 -I "$(dirname "$0")/pipe_guard.py"
