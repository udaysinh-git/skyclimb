#!/usr/bin/env bash
# Runs the latency matrix sequentially. Results append to runs/results.jsonl, console lines to runs/matrix.log.
cd "$(dirname "$0")"
R=${REPS:-8}
run() { node harness.mjs --reps "$R" "$@" 2>&1 | tee -a runs/matrix.log; }
for m in haiku sonnet default; do
  M=(); [ "$m" != default ] && M=(--model "$m")
  run --cell "$m-stripped" "${M[@]}" --config stripped --effort low
  run --cell "$m-stripped-batch" "${M[@]}" --config stripped --effort low --batch
  run --cell "$m-default" "${M[@]}" --config default
  run --cell "$m-default-batch" "${M[@]}" --config default --batch
done
# Isolate the effect of --effort low on the fastest model.
run --cell haiku-stripped-effortdefault --model haiku --config stripped
echo MATRIX_DONE | tee -a runs/matrix.log
