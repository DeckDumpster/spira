# saga-claude

The Claude Code adapter: the one place Claude Code's own output is read. It turns that output, one JSON
event per line, into a [saga](../saga/README.md) as the session runs, and hands the sign-in's usage lines
on. It is a library: `dwarf` uses it for sessions on its own host, [`saga-adapter`](../saga-adapter/README.md)
for sessions elsewhere, and `work review` for the reviewer's transcript.

## Interface

- `launch_flags(partial)`: the flags that make Claude Code report what the adapter reads. `partial` also
  streams the reply as it is written and the hooks' answers.
- `Translator`: one line of output in, the entries it makes out; `translate` and `translate_file` do a whole
  output.
- `Pump`: reads what a growing raw log gains and appends the entries to the saga beside it.
- `UsageTail`: records each `rate_limit_event` window as its Claude config directory's last usage reading.
- `lines`: the output lines a test's stand-in agent writes.

A tool whose first JSON line is a `session_opened` entry writes its own saga, and its lines are kept as they
came.

| Claude Code says | The saga records |
|---|---|
| The session's start | `session_opened`: the model and session id. |
| An assistant message | `message` for words and thinking, `call_started` for each tool use. |
| A tool result | `call_ended`: done, failed or refused. |
| A hook's answer that refuses a call, or delivers an amendment or mail | `from_spira`. |
| The turn's result | `turn_ended`: outcome, reason and spend. A session, usage or rate limit is the account's refusal, not the work's failure. |
| A rejected rate-limit event | `turn_ended`, refused by the account, with the reset time when told. |
| Anything else | `still_working`, at most one every 200 ms for the same state. |

## State it owns

None of its own. `Pump` appends to the saga it is given; `UsageTail` writes usage readings under the run
directory through `spira-config`.

## How it is tested

Recorded Claude Code outputs and the sagas they make, in `tests/fixtures/claude/`, and unit tests beside the
code.
