#!/bin/bash
# Fork-only comparison. The benchmark file is never present during the ordinary suite.
set -euo pipefail
cd "$(dirname "$0")/.."
dest=app/Tests/FreefallAppTests/MacUIBenchmarks.swift
test ! -e "$dest"
cp scripts/MacUIBenchmarks.swift "$dest"
trap 'rm -f "$dest"' EXIT
app/scripts/test.sh -c release --jobs 3 --filter 'MacUIBenchmarks|HistoryWriterTests|HistoryGroupingTests|PopoverTasksTests|VoiceRateEditTests|SystemSpeechRateTests|historyDetailIgnoresASelectionHiddenBySearch|historySearchIgnoresLeadingAndTrailingWhitespace|taskHistoryRetainsOnlyNewestFinishedRunsWithoutDroppingPendingRuns|anUnfinishedRecordOfAnEarlierSessionCountsTowardTheHistoryLimit'
