#!/usr/bin/env bash
# Sourced, never executed.
# testenv-guard.sh — tiny prelude for suites that declare `# requires: testenv` but do
# need a guard. Refuses before any of the suite's own code runs, when
# SPIRA_IN_TESTENV is not 1 (`suite-select header testenv-unmet`,
# spira-config/src/suite_header.rs's `testenv_unmet`).
#
#   HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
#   . "$HERE/testenv-guard.sh"
#
# covers: suite-select/
if suite-select header testenv-unmet "${BASH_SOURCE[1]:-$0}"; then
    printf 'Bail out! %s requires: testenv — run via testenv, not directly (SPIRA_IN_TESTENV != 1)\n' \
        "$(basename "${BASH_SOURCE[1]:-$0}")"
    exit 2
fi
