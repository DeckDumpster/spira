# pilgrim-login

`pilgrim-login` signs a headless agent in to an MCP server as the pilgrim account. The pilgrim persona
walks a shipped feature as a customer, and some features are reached through an MCP server that requires
an OAuth sign-in in a browser; a dwarf has no browser and no person to click. This program completes that
sign-in without either. The `dwarf` runner starts it before a pilgrim session when the bead's repository
names an MCP server. It calls `broker` for a one-time code, the agent's own `mcp login` command, and
`podman` to run a browser.

## Interface

`pilgrim-login <mcp-server-name> <agent-project-dir> [--login-url <base>]`

The base URL defaults to the config key `SPIRA_IDENTITY_LOGIN_URL`. Exit 0 signed in, 1 refused or failed,
2 usage. Output is masked: any token of 20 or more characters is printed as `<x>`.

## State it owns

A temporary directory `pilgrim-login-<pid>`, removed on exit. It also removes the server's entry from the
agent's needs-authentication cache in the home directory after a successful sign-in.

## How it works

1. It asks `broker identity-login-code` for a one-time code and appends it to the base URL. The result must
   be an `http` or `https` URL.
2. It starts the agent's `mcp login --no-browser <name>` on a pseudo-terminal in the project directory and
   waits up to 60 seconds for the command to print an authorization URL.
3. It runs a pinned Playwright container with `podman run --rm -i --network host`, feeding it a script
   compiled into the binary. The script opens the login URL (which signs the browser in as the pilgrim),
   opens the authorization URL, approves the request, and captures the redirect to the callback address.
   The step is bounded at 230 seconds.
4. It types the captured redirect URL into the pseudo-terminal, where the login command is waiting for it,
   and waits up to 90 seconds for success and 30 more for the command to exit.
5. It clears the server's entry in the needs-authentication cache so the next session does not prompt.

## How it fails

| Trigger | Printed | Clears with |
|---|---|---|
| No base URL configured or given | `pilgrim-login: SPIRA_IDENTITY_LOGIN_URL is empty in the config file — refusing` | Set the key or pass `--login-url`. |
| Base is not `http` or `https` | `pilgrim-login: login URL base "<base>" is not an http(s) URL` | Correct the base. |
| Broker cannot be run, or refuses | `cannot run <broker>: …`, or `<broker> identity-login-code refused (<status>)` | The broker's policy admitting the pilgrim. |
| Broker output is not one token | `the broker returned no single-token login code` | Check the broker. |
| Login command prints no authorization URL in 60 seconds | `claude printed no authorization URL:` and the masked tail of its output | Check the server name and that the server is reachable. |
| Browser step returns no redirect | `the browser step did not return a redirect` | Check the identity provider and the container runtime. |
| Login command does not report success | `claude mcp login did not succeed (<status>)` and the masked tail | Rerun; each run mints a new code. |

Every failure is printed with the `pilgrim-login: ` prefix and exits 1.

## How it is tested

`tests/signin.rs` tests only the construction and validation of the login URL. The pseudo-terminal
exchange, the container step and the cache edit have no automated test.

See also [the group document](../docs/components/dwarves-and-work.md).
