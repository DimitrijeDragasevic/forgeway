# One sample from a probe result (measure.sh's record; tested by test_record.py).
#
#   jq -cn --argjson r PROBE_JSON --argjson x EXTRA_JSON --arg kind --arg method --arg build
#          --arg variant --argjson run --argjson copy --argjson wc --arg wi --arg exp
#          --arg vsum --argjson vns --argjson vt -f record.jq
#
# $vsum is the checksum /verify answered, "timeout" when it gave no answer
# within $vt seconds, or "error". A copy that does not answer is a failed copy,
# of one of two kinds, treated the same: no answer to /state within the
# probe's limit while the restore command itself did not fail
# (no_state_answer), or an answer to /state with the right state and then no
# answer to /verify within $vt s (wedged). A failed copy is counted, not a
# failed check; every other way state_ok can be false (a wrong state, a failed
# restore command, a negative duration) is a failed check.
($r.body // {}) as $s
| {kind: $kind, method: $method, build: $build, variant: $variant, run: $run, copy: $copy,
   ok: ($r.ok == true), error: $r.error,
   first_response_ms: $r.first_response_ms, cmd_exit_ms: $r.cmd_exit_ms, cmd_rc: $r.cmd_rc,
   probe: ($r | del(.ok, .error, .body, .first_response_ms, .cmd_exit_ms, .cmd_rc)),
   counter: $s.counter, instance: $s.instance,
   counter_ok: ($s.counter == $wc),
   checksum_ok: ($s.checksum == $exp),
   instance_ok: (if $wi == "" then ($s.instance != null) else ($s.instance == $wi) end),
   verify_ok: ($vsum == $exp), verify_ms: (($vns / 1000 | floor) / 1000),
   verify_timeout_s: $vt}
| .durations_ok = ([.first_response_ms, .cmd_exit_ms, .verify_ms, .probe.answered_sent_ms,
                    .probe.probe_start_ms, .probe.first_response_from_cmd_start_ms]
                   | map(select(. != null)) | all(. >= 0))
| .no_state_answer = ((.ok | not) and ((.error // "") | startswith("no 200 within"))
                      and (.cmd_rc == null or .cmd_rc == 0))
| .wedged = (.ok and $vsum == "timeout")
| .failed_copy = (.no_state_answer or .wedged)
| .state_ok = (.ok and .cmd_rc == 0 and .counter_ok and .checksum_ok and .instance_ok
               and (.verify_ok or .wedged) and .durations_ok)
| .check_failed = ((.durations_ok | not) or ((.state_ok | not) and (.no_state_answer | not)))
| . + $x
