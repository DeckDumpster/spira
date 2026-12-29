# The release states the models

The models a release ships are in `spira/conf.toml.d/models.toml`. A role or a model setting
(`gate_judge_model`, `reflect_model`, `test_review_model`) that `spira.toml` leaves unset runs on
them, and a new `spira.toml` is written without them. There is no built-in default: with no value
from either file, the reader refuses by name.

Nothing to do on an existing installation: the values its `spira.toml` holds keep winning. To follow
the release's model instead, remove the key with `spira-config unset`.

`spira-config rune model <persona>` no longer takes a default argument.
