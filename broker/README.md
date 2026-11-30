# broker

`broker` hands out narrow, audited access to things a dwarf must not hold credentials for. A dwarf sometimes
needs to read a CI run's failures on the forge, the code-hosting service, or needs a short-lived credential;
giving it the underlying key would give it far more. This program holds the key and answers only specific
questions. It is called by [`gh-intake`](../gh-intake/README.md) for a token, by [`loom`](../loom/README.md)
for a run's failing jobs, and by [`pilgrim-login`](../pilgrim-login/README.md) for a login code. It calls
`openssl`, `curl`, `ssh` and the forge's client, and counts its forge calls through
[`forge`](../forge/README.md). It is unrelated to the unit `systemd/spira-broker.service`, which runs the
message broker. See [rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The program is `broker`. A usage error exits 2; a failure exits 1.

| Verb | What it does |
|---|---|
| `broker token` | print a short-lived installation token for the harness's GitHub App |
| `broker read run-jobs <repo>/<id>` | per job of a CI run: conclusion, link, the failing step and its first error lines |
| `broker read run-view <repo>/<id>` | the run's summary |
| `broker read artifact-download <repo>/<id> [--artifact NAME] [--output-dir DIR]` | download a run's artifact |
| `broker identity-login-code` | print a one-time login code for the test identity |

| Key | Used by | Meaning |
|---|---|---|
| `SPIRA_GH_APP_ID`, `SPIRA_GH_APP_INSTALLATION_ID`, `SPIRA_GH_APP_KEY` | `token` | the App, its installation, and the path of its private key |
| `SPIRA_BROKER_GH`, `SPIRA_BROKER_GH_TOKEN`, `SPIRA_BROKER_GH_CONFIG_DIR` | `read` | the client program and its fallback credentials |
| `SPIRA_REPO_MAP` | `read` | the repository map; a repository not in it is refused |
| `SPIRA_PILGRIM_ACCOUNT`, `SPIRA_IDENTITY_LOGIN_TTL_SECS`, `SPIRA_IDENTITY_LOGIN_HOST`, `SPIRA_IDENTITY_LOGIN_CMD` | `identity-login-code` | the account, the code's lifetime (1 to 3600 seconds), and where and how to mint it |
| `SPIRA_RUNE`, `SPIRA_WORK_BEAD_ID` | `identity-login-code` | who is asking and for which bead |

## State it owns

| Path | What it is |
|---|---|
| `<run>/broker/gh-token.json` | the cached installation token and its expiry, mode 600 |
| `<run>/broker/artifacts/<id>/` | downloaded artifacts, when no output directory is given |
| `<run>/broker/identity-login-code.log` | one line per use of `identity-login-code` |

## How it works

At start the program resolves the harness configuration and merges it into its own environment. It refuses
to run on configuration that does not resolve.

`token` returns the cached token while it has more than 300 seconds left. Otherwise it builds a JSON Web
Token for the App, valid from 60 seconds ago to 540 seconds ahead, signs it with the private key by running
`openssl`, and exchanges it for an installation token with one `curl` request. The new token is written to
the cache and printed.

`read` looks the repository up in the repository map and refuses any name not found there, so the verb
cannot be pointed at an arbitrary repository. It then runs the forge client with credentials chosen in
order: the App token, else `SPIRA_BROKER_GH_TOKEN`, else a client configuration directory. `run-jobs`
reduces a run to what a dwarf needs to act: for each job its conclusion and link, and for a failed job the
failing step and the first five error lines, each cut to 300 characters. Each call is counted as
`broker:<verb>`.

`identity-login-code` is restricted twice. Only the rune named `pilgrim` may call it, and only with a work
bead id set. The account name must match a fixed character set. It then runs the configured command on the
configured host over `ssh` in batch mode, under a five-second limit, and accepts the reply only if it is a
single token of at most 256 characters. Every call, allowed or refused, is logged.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| "refusing to run on unresolved config", exit 1 | the configuration did not resolve | fix the configuration |
| `token` exit 1 naming a key | an App key is unset or the key file unreadable | set the three App keys |
| `token` exit 1 with the service's reply | the exchange was refused | check the App id and installation id |
| `read` exit 1, repository unknown | the name is not in the repository map | use a registered repository |
| `read` exit 1 with the client's message | no credential worked, or the run does not exist | check the id and the credentials |
| `identity-login-code` refused | wrong rune, no bead id, bad account or lifetime | only the pilgrim's session may ask |
| `identity-login-code` exit 1 after five seconds | the host did not answer | restore the host |
| reply rejected | the host returned more than one token | fix the configured command |

## How it is tested

Unit tests sit beside the code in `login.rs`, `read.rs`, `repo_map.rs`, `policy.rs` and `telemetry.rs`. They
cover the repository map lookup, the reduction of a run's jobs to failing steps and error lines, and the
validation around the login code. `token.rs` has no tests: the cache's expiry rule, the signing and the
exchange with the real service are not exercised.
