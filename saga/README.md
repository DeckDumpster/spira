# saga

The record of one session: one JSON entry per line, appended while the session runs. An adapter writes it,
and everything that reads a session reads it and nothing else. This crate is the format and its strict
reader; it is a library with no program.

## Interface

A saga file is `<run>/<bead>.saga`, beside the session's raw log `<run>/<bead>.log` (`saga_path`). It holds
one section per attempt, each headed by the attempt's mark line.

Every entry carries `at`, in milliseconds since the epoch, and `entry`, one of:

| Entry | What it records |
|---|---|
| `session_opened` | The format version, the tool, its model and session id, and what the tool declares it can do: the kinds of call it asks about, whether a refusal carries a reason, how a message reaches it mid-session, whether it resumes and whether it reports exit codes. |
| `message` | Words from Spira, the agent or a sub-agent: said, thinking or plan. |
| `call_started`, `call_ended` | A tool call: its id, kind, the tool's own name for it and its input; then how it ended (done, failed, refused, stopped or timed out), with exit code and output. |
| `still_working` | A sign of life: whether the model or a command is busy, and whether it made progress. |
| `from_spira` | What Spira told the agent: mail, an amendment or a refusal. |
| `turn_ended` | How and why a turn ended, the tool's final words, and what the turn spent. |

A fact a tool may or may not report is `Told`: in full, in part or not. What is untold is never guessed.

Readers use `read_attempt` (the current attempt), `read_tail` (its last bytes) and `entries`;
`check_output` judges what a session's writer put out, `drop_unterminated` cuts a line never ended, and
`time::parse_ms` is the one timestamp reader. `make` builds entries for tests.

`VERSION` is the one version of the format, and a release carries it in `spira/saga-version`, so that an
activation that changes it first lets running sessions finish.

## How it fails

A reader given another version, a line it cannot read, or a saga that does not open with `session_opened`
refuses with `refused saga <path>:<line>: <why>`. A last line not yet ended is still being written and
waits.

## How it is tested

Unit tests, and `tests/it`, which holds the format to recorded Agent Client Protocol sessions in
`tests/fixtures/acp/`.
